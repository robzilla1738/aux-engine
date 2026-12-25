use super::*;

/// Installed DOM object roots.
pub(crate) struct InstalledDom {
    pub document: Root<JsCell>,
    pub cache: Root<JsCell>,
    pub node_proto: Root<JsCell>,
    pub element_proto: Root<JsCell>,
    pub html_element_proto: Root<JsCell>,
    pub html_div_proto: Root<JsCell>,
    pub html_span_proto: Root<JsCell>,
    pub html_unknown_proto: Root<JsCell>,
    /// The remaining HTML element interface prototypes, keyed by their
    /// interface name; `dom_element_proto_root` looks them up by tag.
    pub html_interfaces: Vec<(&'static str, Root<JsCell>)>,
    pub character_data_proto: Root<JsCell>,
    pub text_proto: Root<JsCell>,
    pub document_proto: Root<JsCell>,
    pub fragment_proto: Root<JsCell>,
    pub shadow_root_proto: Root<JsCell>,
    pub style_sheet_list_proto: Root<JsCell>,
    pub style_sheet_proto: Root<JsCell>,
    pub comment_proto: Root<JsCell>,
    pub doctype_proto: Root<JsCell>,
    pub token_list_proto: Root<JsCell>,
    pub token_list_cache: Root<JsCell>,
    pub implementation_proto: Root<JsCell>,
    pub implementation: Root<JsCell>,
    pub mutation_observer_proto: Root<JsCell>,
    pub mutation_record_proto: Root<JsCell>,
    pub observers: Root<JsCell>,
    pub range_proto: Root<JsCell>,
    pub range_cache: Root<JsCell>,
    pub static_range_proto: Root<JsCell>,
    pub node_iterator_proto: Root<JsCell>,
    pub parser_proto: Root<JsCell>,
    pub rect_list_proto: Root<JsCell>,
    pub node_list_proto: Root<JsCell>,
    pub html_collection_proto: Root<JsCell>,
    pub html_options_collection_proto: Root<JsCell>,
    pub html_all_collection_proto: Root<JsCell>,
    pub radio_node_list_proto: Root<JsCell>,
    pub string_list_proto: Root<JsCell>,
    pub tree_walker_proto: Root<JsCell>,
    pub html_form_proto: Root<JsCell>,
    pub html_form_controls_proto: Root<JsCell>,
    pub html_input_proto: Root<JsCell>,
    pub html_textarea_proto: Root<JsCell>,
    pub html_select_proto: Root<JsCell>,
    pub html_option_proto: Root<JsCell>,
    pub html_button_proto: Root<JsCell>,
    pub html_fieldset_proto: Root<JsCell>,
    pub form_data_proto: Root<JsCell>,
    /// Hidden Web Storage objects installed with the document (WHATWG HTML §12.2).
    pub web_storage_local: Root<JsCell>,
    pub web_storage_session: Root<JsCell>,
    pub attr_proto: Root<JsCell>,
    pub named_node_map_proto: Root<JsCell>,
    pub string_map_proto: Root<JsCell>,
    pub style_proto: Root<JsCell>,
    pub event_proto: Root<JsCell>,
    pub custom_event_proto: Root<JsCell>,
    pub ui_event_proto: Root<JsCell>,
    pub focus_event_proto: Root<JsCell>,
    pub mouse_event_proto: Root<JsCell>,
    pub wheel_event_proto: Root<JsCell>,
    pub keyboard_event_proto: Root<JsCell>,
    pub composition_event_proto: Root<JsCell>,
    pub input_event_proto: Root<JsCell>,
    pub error_event_proto: Root<JsCell>,
    pub touch_event_proto: Root<JsCell>,
    pub pi_proto: Root<JsCell>,
    pub transition_event_proto: Root<JsCell>,
    pub animation_event_proto: Root<JsCell>,
    pub before_unload_proto: Root<JsCell>,
    pub drag_event_proto: Root<JsCell>,
    pub hash_change_proto: Root<JsCell>,
    pub message_event_proto: Root<JsCell>,
    pub storage_event_proto: Root<JsCell>,
    pub text_event_proto: Root<JsCell>,
    pub device_motion_proto: Root<JsCell>,
    pub device_orientation_proto: Root<JsCell>,
    pub xml_document_proto: Root<JsCell>,
    pub event_target_proto: Root<JsCell>,
    pub dom_exception_proto: Root<JsCell>,
    pub listeners: Root<JsCell>,
    pub last_error: Root<JsCell>,
    pub click_in_progress: Root<JsCell>,
    pub event_handlers: Root<JsCell>,
}

/// Installs the global `document`/interface objects, the wrapper prototypes, and
/// the handle cache.
///
/// Spec: WHATWG HTML §7.3 (`Window.document`) and WHATWG DOM §4.4–§4.6, plus
/// WHATWG Web IDL §3.7.1 for the interface objects. The wrapper prototypes are
/// hidden roots as well as the `prototype` of a global interface object, so a
/// script cannot construct a forged wrapper: only the host can supply a handle,
/// and the receiver brand is the [`KIND_DOM_NODE`] cell kind.
///
/// `documentElement` and `body` accessors call the host on every read, so
/// they stay live as parsing or script mutation adds and removes elements; a
/// host without either answers `null`.
pub(crate) fn install_dom<'gc>(
    scope: &mut GcScope<'gc>,
    document_handle: u64,
) -> Result<InstalledDom, GcError> {
    let nodes = install_dom_nodes(scope, document_handle)?;
    let events = install_dom_events(scope, &nodes)?;
    let DomNodesPart {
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
        ..
    } = nodes;
    let DomEventsPart {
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
        ..
    } = events;
    // WHATWG HTML §6.5: one click-in-progress flag per element, keyed by handle.
    let click_in_progress = ordinary(scope)?;
    set_proto(scope, click_in_progress, object_proto)?;
    // WHATWG HTML §8.1.8.1: compiled `on<type>` content attributes, keyed by
    // element handle and event type.
    let event_handlers = ordinary(scope)?;
    set_proto(scope, event_handlers, object_proto)?;
    def_gc(scope, global, "Event", event_ctor, true, false, true)?;
    def_gc(
        scope,
        global,
        "CustomEvent",
        custom_event_ctor,
        true,
        false,
        true,
    )?;
    // `DOMException` is the error type of every DOM algorithm, and the default
    // `AbortError`/`TimeoutError` reasons must satisfy `instanceof DOMException`
    // (WHATWG Web IDL §4.4, WHATWG DOM §3.3.2).
    let dom_exception_proto =
        install_dom_exception(scope, global, error_proto, string_proto, function_proto)?;
    // `AbortSignal` is an `EventTarget` and its abort event is a real DOM
    // `Event`, so the abort interfaces are installed with the document's
    // platform objects (WHATWG DOM §3.2–§3.3).
    let event_target_proto = ordinary(scope)?;
    set_proto(scope, event_target_proto, object_proto)?;
    def_brand(scope, event_target_proto, string_proto, "EventTarget")?;
    let event_target_ctor = def_constructible_interface(
        scope,
        "EventTarget",
        0,
        N_EVENT_TARGET_CTOR,
        event_target_proto,
        function_proto,
        None,
    )?;
    install_enumerable(
        scope,
        event_target_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "addEventListener",
                id: N_EVENT_TARGET_ADD_LISTENER,
                length: 2,
            },
            Method {
                name: "removeEventListener",
                id: N_EVENT_TARGET_REMOVE_LISTENER,
                length: 2,
            },
            Method {
                name: "dispatchEvent",
                id: N_EVENT_TARGET_DISPATCH_EVENT,
                length: 1,
            },
        ],
    )?;
    def_gc(
        scope,
        global,
        "EventTarget",
        event_target_ctor,
        true,
        false,
        true,
    )?;
    set_proto(scope, node_proto, event_target_proto)?;
    set_proto(scope, node_ctor, event_target_ctor)?;
    install_abort(
        scope,
        global,
        event_proto,
        event_target_proto,
        event_target_ctor,
        object_proto,
        string_proto,
        function_proto,
    )?;

    let cache = ordinary(scope)?;
    set_proto(scope, cache, object_proto)?;
    crate::exec::xpath::install(
        scope,
        global,
        cache,
        document_proto,
        object_proto,
        string_proto,
        function_proto,
    )?;
    crate::exec::xslt::install(
        scope,
        global,
        cache,
        object_proto,
        string_proto,
        function_proto,
    )?;
    if let Some((proto, image_data_proto, path2d_proto)) = canvas_context_proto {
        def_gc(
            scope,
            cache,
            crate::exec::canvas2d::CONTEXT_PROTO_KEY,
            proto,
            false,
            false,
            false,
        )?;
        def_gc(
            scope,
            cache,
            crate::exec::canvas2d::IMAGE_DATA_PROTO_KEY,
            image_data_proto,
            false,
            false,
            false,
        )?;
        def_gc(
            scope,
            cache,
            crate::exec::canvas2d::PATH2D_PROTO_KEY,
            path2d_proto,
            false,
            false,
            false,
        )?;
        if let Some(canvas_element_proto) = HTML_INTERFACES
            .iter()
            .position(|entry| entry.name == "HTMLCanvasElement")
            .map(|index| html_interface_protos[index])
        {
            crate::exec::canvas2d::install_extra(
                scope,
                global,
                cache,
                object_proto,
                string_proto,
                function_proto,
                event_target_proto,
                event_target_ctor,
                image_data_proto,
                canvas_element_proto,
            )?;
        }
    }
    // `Event.prototype.isTrusted` is `[LegacyUnforgeable]` (WHATWG DOM §2.2),
    // so every event carries its own accessor. One shared getter function keeps
    // two events' descriptors identical, and the hidden cache owns it for the
    // event allocators.
    let is_trusted_getter = make_fn(
        scope,
        "get isTrusted",
        0,
        N_EVENT_IS_TRUSTED,
        function_proto,
        false,
    )?;
    def_dom_attribute_pair(
        scope,
        event_proto,
        "isTrusted",
        Some(is_trusted_getter),
        None,
    )?;
    def_gc(
        scope,
        cache,
        "event.isTrusted.getter",
        is_trusted_getter,
        true,
        false,
        true,
    )?;
    crate::exec::web_animation::install_prototypes(scope, cache, object_proto, function_proto)?;

    let file_reader_proto = ordinary(scope)?;
    set_proto(scope, file_reader_proto, event_target_proto)?;
    def_brand(scope, file_reader_proto, string_proto, "FileReader")?;
    let file_reader_ctor = def_constructible_interface(
        scope,
        "FileReader",
        0,
        N_FILE_READER_CTOR,
        file_reader_proto,
        function_proto,
        Some(event_target_ctor),
    )?;
    def_gc(
        scope,
        cache,
        "fileReader.proto",
        file_reader_proto,
        false,
        false,
        false,
    )?;
    def_gc(
        scope,
        cache,
        "cdataSection.proto",
        cdata_section_proto,
        false,
        false,
        false,
    )?;
    def_gc(
        scope,
        global,
        "FileReader",
        file_reader_ctor,
        true,
        false,
        true,
    )?;
    install_channel_messaging(
        scope,
        global,
        cache,
        object_proto,
        string_proto,
        function_proto,
        event_target_proto,
        event_target_ctor,
    )?;
    if let Ok(perf_obj) = scope.handle_from_named_root::<JsCell>(PERF_OBJECT_ROOT)
        && let Some(perf_proto) = scope.read_field(perf_obj, |cell| cell.proto())?
    {
        set_proto(scope, perf_proto, event_target_proto)?;
    }
    // WHATWG HTML §7.3 and Web IDL §3.7.1: the realm global is the `Window`
    // platform object. Its prototype chain passes through `Window.prototype`
    // and then `EventTarget.prototype`, and the non-constructible interface
    // object is exposed as `window.Window`. Besides being the correct object
    // model, the presence of this interface object is how the Web IDL harness
    // recognizes a window global when applying `[Exposed=Window]`.
    let window_proto = ordinary(scope)?;
    set_proto(scope, window_proto, event_target_proto)?;
    def_brand(scope, window_proto, string_proto, "Window")?;
    let window_ctor = def_interface(
        scope,
        "Window",
        window_proto,
        function_proto,
        Some(event_target_ctor),
    )?;
    set_proto(scope, global, window_proto)?;
    def_gc(scope, global, "Window", window_ctor, true, false, true)?;
    crate::exec::events::install(
        scope,
        global,
        cache,
        object_proto,
        string_proto,
        function_proto,
        event_proto,
        event_ctor,
        document_proto,
        window_proto,
        message_event_proto,
        storage_event_proto,
    )?;
    // Per-document identities are keyed by handle on a null-prototype object.
    let font_sets = ordinary(scope)?;
    let font_set_proto = ordinary(scope)?;
    set_proto(scope, font_set_proto, event_target_proto)?;
    def_brand(scope, font_set_proto, string_proto, "FontFaceSet")?;
    def_dom_attribute(
        scope,
        font_set_proto,
        "ready",
        N_FONT_SET_READY,
        function_proto,
    )?;
    def_dom_attribute(
        scope,
        font_set_proto,
        "size",
        N_FONT_SET_SIZE,
        function_proto,
    )?;
    def_dom_attribute(
        scope,
        font_set_proto,
        "status",
        N_FONT_SET_STATUS,
        function_proto,
    )?;
    install_enumerable(
        scope,
        font_set_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "has",
                id: N_FONT_SET_HAS,
                length: 1,
            },
            Method {
                name: "forEach",
                id: N_FONT_SET_FOR_EACH,
                length: 1,
            },
            Method {
                name: "values",
                id: N_FONT_SET_VALUES,
                length: 0,
            },
            Method {
                name: "keys",
                id: N_FONT_SET_KEYS,
                length: 0,
            },
            Method {
                name: "entries",
                id: N_FONT_SET_ENTRIES,
                length: 0,
            },
            Method {
                name: "check",
                id: N_FONT_SET_CHECK,
                length: 1,
            },
            Method {
                name: "load",
                id: N_FONT_SET_LOAD,
                length: 1,
            },
        ],
    )?;
    let font_set_iter = make_fn(
        scope,
        "[Symbol.iterator]",
        0,
        N_FONT_SET_VALUES,
        function_proto,
        false,
    )?;
    def_sym(scope, font_set_proto, SYM_ITERATOR, font_set_iter)?;
    let font_set_ctor = def_interface(
        scope,
        "FontFaceSet",
        font_set_proto,
        function_proto,
        Some(event_target_ctor),
    )?;
    def_gc(
        scope,
        global,
        "FontFaceSet",
        font_set_ctor,
        true,
        false,
        true,
    )?;
    def_gc(scope, cache, "fontSets", font_sets, false, false, false)?;
    def_gc(
        scope,
        font_sets,
        "prototype",
        font_set_proto,
        false,
        false,
        false,
    )?;
    def_gc(
        scope,
        font_set_proto,
        "constructor",
        font_set_ctor,
        true,
        false,
        true,
    )?;
    def_dom_attribute(
        scope,
        document_proto,
        "fonts",
        N_DOCUMENT_FONTS,
        function_proto,
    )?;

    // `document.implementation` is `[SameObject]` per Document (WHATWG DOM §4.7).
    // The wrapper cache keys it by document handle, exactly like node wrappers,
    // so a second Document gets its own instance.
    def_gc_key(
        scope,
        cache,
        Key::Str(format!("i{document_handle}").into()),
        implementation,
        true,
        false,
        false,
    )?;
    let token_list_cache = ordinary(scope)?;
    set_proto(scope, token_list_cache, object_proto)?;

    // `CustomElementRegistry` (WHATWG HTML §4.13.4). The interface object and
    // prototype are the Web IDL shapes; the single registry object is the
    // `Window.customElements` getter. The registry's definitions, element
    // states, construction stack, reaction guard, and `whenDefined` promises
    // live on the hidden DOM cache object so no script-visible property leaks.
    let ce_proto = ordinary(scope)?;
    set_proto(scope, ce_proto, object_proto)?;
    def_brand(scope, ce_proto, string_proto, "CustomElementRegistry")?;
    let ce_ctor = def_interface(
        scope,
        "CustomElementRegistry",
        ce_proto,
        function_proto,
        None,
    )?;
    install_enumerable(
        scope,
        ce_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "define",
                id: N_CE_DEFINE,
                length: 2,
            },
            Method {
                name: "get",
                id: N_CE_GET,
                length: 1,
            },
            Method {
                name: "whenDefined",
                id: N_CE_WHEN_DEFINED,
                length: 1,
            },
            Method {
                name: "upgrade",
                id: N_CE_UPGRADE,
                length: 1,
            },
        ],
    )?;
    let custom_elements = ordinary(scope)?;
    set_proto(scope, custom_elements, ce_proto)?;
    def_gc(
        scope,
        cache,
        "window.customElements.object",
        custom_elements,
        false,
        false,
        false,
    )?;
    def_gc(
        scope,
        global,
        "customElements",
        custom_elements,
        false,
        false,
        true,
    )?;
    def_gc(
        scope,
        global,
        "CustomElementRegistry",
        ce_ctor,
        true,
        false,
        true,
    )?;
    let ce_defs = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_ARRAY);
        cell.set_proto(token.field(array_proto));
        cell
    })?;
    let ce_elements = ordinary(scope)?;
    set_proto(scope, ce_elements, object_proto)?;
    let ce_state = ordinary(scope)?;
    set_proto(scope, ce_state, object_proto)?;
    def_num(
        scope,
        ce_state,
        "busy",
        value::float_bits(0.0),
        true,
        false,
        false,
    )?;
    def_num(
        scope,
        ce_state,
        "dirty",
        value::float_bits(0.0),
        true,
        false,
        false,
    )?;
    let ce_when = ordinary(scope)?;
    set_proto(scope, ce_when, object_proto)?;
    def_gc(scope, cache, "ce.defs", ce_defs, true, false, false)?;
    def_gc(scope, cache, "ce.elements", ce_elements, true, false, false)?;
    def_gc(scope, cache, "ce.state", ce_state, true, false, false)?;
    def_gc(scope, cache, "ce.when", ce_when, true, false, false)?;

    let document = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_DOM_NODE);
        cell.set_proto(token.field(document_proto));
        cell.set_text(document_handle.to_string());
        cell
    })?;
    // WHATWG HTML `Document.documentElement` and `Document.body` are prototype
    // accessors, not own data on the realm's document object: a second Document
    // (`DOMParser`, `createHTMLDocument`) answers from its own receiver handle.
    def_dom_attribute(
        scope,
        document_proto,
        "documentElement",
        N_DOM_DOCUMENT_ELEMENT,
        function_proto,
    )?;
    def_dom_attribute(scope, document_proto, "body", N_DOM_BODY, function_proto)?;
    def_dom_attribute(
        scope,
        document_proto,
        "scrollingElement",
        N_DOM_SCROLLING_ELEMENT,
        function_proto,
    )?;
    // `Document.head` answers from the receiver's own tree, so a second
    // document (`DOMParser`, `createHTMLDocument`) reports its own head.
    def_dom_attribute(scope, document_proto, "head", N_DOM_HEAD, function_proto)?;
    // WHATWG DOM §4.5 metadata and browsing-context members. `URL` and
    // `documentURI` are `"about:blank"` (no URL is modelled), `compatMode`
    // reflects the parsed document mode, `characterSet`/`charset`/`inputEncoding`
    // are `"UTF-8"`, `referrer` returns `""`, and `defaultView` resolves to the
    // browsing context's `Window` (or `null` for detached documents).
    // `Document.prototype.location` is installed by `navigation::install`.
    for (key, id) in [
        ("URL", N_DOM_URL),
        ("documentURI", N_DOM_DOCUMENT_URI),
        ("compatMode", N_DOM_COMPAT_MODE),
        ("characterSet", N_DOM_CHARACTER_SET),
        ("charset", N_DOM_CHARACTER_SET),
        ("inputEncoding", N_DOM_CHARACTER_SET),
        ("contentType", N_DOM_CONTENT_TYPE),
        ("referrer", N_DOM_REFERRER),
        ("defaultView", N_DOM_DEFAULT_VIEW),
        ("readyState", N_DOM_READY_STATE),
    ] {
        def_dom_attribute(scope, document_proto, key, id, function_proto)?;
    }
    def_dom_accessor(
        scope,
        document_proto,
        "domain",
        N_DOM_DOMAIN,
        Some(N_DOM_DOMAIN_SET),
        function_proto,
    )?;
    def_dom_accessor(
        scope,
        document_proto,
        "cookie",
        N_DOM_COOKIE,
        Some(N_DOM_COOKIE_SET),
        function_proto,
    )?;
    // `XMLDocument.prototype` (WHATWG DOM §4.5): the interface of
    // `createDocument` results. Inherits `Document.prototype`; only the host
    // creates instances, so the constructor stays illegal.
    let xml_document_proto = ordinary(scope)?;
    set_proto(scope, xml_document_proto, document_proto)?;
    def_brand(scope, xml_document_proto, string_proto, "XMLDocument")?;
    let xml_document_ctor = def_interface(
        scope,
        "XMLDocument",
        xml_document_proto,
        function_proto,
        Some(document_ctor),
    )?;
    def_gc_key(
        scope,
        cache,
        Key::Str(format!("n{document_handle}").into()),
        document,
        true,
        false,
        false,
    )?;
    // `[SameObject] readonly attribute Document document` (WHATWG HTML §7.3):
    // a non-writable data property is this tier's readonly attribute.
    def_gc(scope, global, "document", document, false, false, true)?;
    // A document environment makes the realm global the `Window` object; the
    // conventional aliases point at it directly (WHATWG HTML §7.3).
    def_gc(scope, global, "window", global, false, true, false)?;
    def_gc(scope, global, "self", global, false, true, false)?;
    // `Window.prototype.event` (WHATWG HTML §7.3, `[Replaceable] readonly attribute any event`).
    let win_event_get = make_fn(
        scope,
        "get event",
        0,
        N_WINDOW_EVENT_GET,
        function_proto,
        false,
    )?;
    let win_event_set = make_fn(
        scope,
        "set event",
        1,
        N_WINDOW_EVENT_SET,
        function_proto,
        false,
    )?;
    def_enumerable_accessor_pair(
        scope,
        global,
        "event",
        Some(win_event_get),
        Some(win_event_set),
    )?;
    // `Window` is an `EventTarget` (WHATWG HTML §7.3, WHATWG DOM §2.7). The
    // global has no host handle, so these register in the shared listener
    // registry under `window_event::WINDOW_TARGET_KEY`.
    install(
        scope,
        global,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "addEventListener",
                id: N_WINDOW_ADD_LISTENER,
                length: 2,
            },
            Method {
                name: "removeEventListener",
                id: N_WINDOW_REMOVE_LISTENER,
                length: 2,
            },
            Method {
                name: "dispatchEvent",
                id: N_WINDOW_DISPATCH_EVENT,
                length: 1,
            },
        ],
    )?;
    // Selection API §Extensions to `Window`: `Window.getSelection()` forwards to
    // `document.getSelection()`. The realm global is the `Window` object.
    let window_get_selection = make_fn(
        scope,
        "getSelection",
        0,
        N_DOM_GET_SELECTION,
        function_proto,
        false,
    )?;
    def_gc(
        scope,
        global,
        "getSelection",
        window_get_selection,
        true,
        false,
        true,
    )?;
    // CSSOM View §4: viewport dimensions in CSS pixels. These are accessor
    // properties of the window object rather than author-replaceable data.
    def_dom_attribute(
        scope,
        global,
        "innerWidth",
        N_WINDOW_INNER_WIDTH,
        function_proto,
    )?;
    def_dom_attribute(
        scope,
        global,
        "innerHeight",
        N_WINDOW_INNER_HEIGHT,
        function_proto,
    )?;
    def_dom_attribute(scope, global, "scrollX", N_WINDOW_SCROLL_X, function_proto)?;
    def_dom_attribute(
        scope,
        global,
        "pageXOffset",
        N_WINDOW_SCROLL_X,
        function_proto,
    )?;
    def_dom_attribute(scope, global, "scrollY", N_WINDOW_SCROLL_Y, function_proto)?;
    def_dom_attribute(
        scope,
        global,
        "pageYOffset",
        N_WINDOW_SCROLL_Y,
        function_proto,
    )?;
    for (name, id) in [
        ("scroll", N_WINDOW_SCROLL),
        ("scrollTo", N_WINDOW_SCROLL),
        ("scrollBy", N_WINDOW_SCROLL_BY),
    ] {
        let f = make_fn(scope, name, 2, id, function_proto, false)?;
        def_gc(scope, global, name, f, true, false, true)?;
    }
    let get_computed_style = make_fn(
        scope,
        "getComputedStyle",
        1,
        N_WAAPI_GET_COMPUTED_STYLE,
        function_proto,
        false,
    )?;
    def_gc(
        scope,
        global,
        "getComputedStyle",
        get_computed_style,
        true,
        false,
        true,
    )?;
    // Web IDL §3.7.1: each interface is a function object with a non-writable,
    // non-enumerable, non-configurable `prototype`; calling or constructing it
    // throws "Illegal constructor" because every instance is host-created.
    // Interface objects inherit their parent interface object, so static
    // members resolve through the chain exactly as in `Element` -> `Node`.
    for (name, ctor) in [
        ("Node", node_ctor),
        ("Element", element_ctor),
        ("HTMLElement", html_element_ctor),
        ("HTMLDivElement", html_div_ctor),
        ("HTMLSpanElement", html_span_ctor),
        ("HTMLUnknownElement", html_unknown_ctor),
        ("CharacterData", character_data_ctor),
        ("Text", text_ctor),
        ("CDATASection", cdata_section_ctor),
        ("Comment", comment_ctor),
        ("ProcessingInstruction", pi_ctor),
        ("Document", document_ctor),
        ("XMLDocument", xml_document_ctor),
        ("DocumentFragment", fragment_ctor),
        ("ShadowRoot", shadow_root_ctor),
        ("DocumentType", doctype_ctor),
        ("DOMTokenList", token_list_ctor),
        ("DOMImplementation", implementation_ctor),
        ("MutationObserver", mutation_observer_ctor),
        ("MutationRecord", mutation_record_ctor),
        ("AbstractRange", abstract_range_ctor),
        ("NodeRange", node_range_ctor),
        ("Range", range_ctor),
        ("StaticRange", static_range_ctor),
        ("Selection", selection_ctor),
        ("NodeIterator", node_iterator_ctor),
        ("DOMRectList", rect_list_ctor),
        ("NodeList", node_list_ctor),
        ("StyleSheetList", style_sheet_list_ctor),
        ("StyleSheet", style_sheet_base_ctor),
        ("CSSStyleSheet", style_sheet_ctor),
        ("HTMLCollection", html_collection_ctor),
        ("NodeFilter", node_filter_ctor),
        ("TreeWalker", tree_walker_ctor),
        ("HTMLFormElement", html_form_ctor),
        ("HTMLFormControlsCollection", html_form_controls_ctor),
        ("HTMLInputElement", html_input_ctor),
        ("HTMLTextAreaElement", html_textarea_ctor),
        ("HTMLButtonElement", html_button_ctor),
        ("HTMLSelectElement", html_select_ctor),
        ("HTMLOptionElement", html_option_ctor),
        ("HTMLFieldSetElement", html_fieldset_ctor),
        ("FormData", form_data_ctor),
        ("Attr", attr_ctor),
        ("NamedNodeMap", named_node_map_ctor),
        ("DOMStringMap", string_map_ctor),
        ("CSSStyleDeclaration", style_ctor),
    ] {
        def_gc(scope, global, name, ctor, true, false, true)?;
    }
    // `DOMParser` is constructible, so it is registered separately from the
    // host-created interfaces above.
    def_gc(scope, global, "DOMParser", parser_ctor, true, false, true)?;
    let xml_ser_proto = ordinary(scope)?;
    set_proto(scope, xml_ser_proto, object_proto)?;
    install_enumerable(
        scope,
        xml_ser_proto,
        object_proto,
        string_proto,
        function_proto,
        &[Method {
            name: "serializeToString",
            id: N_XML_SERIALIZER_SERIALIZE,
            length: 1,
        }],
    )?;
    def_brand(scope, xml_ser_proto, string_proto, "XMLSerializer")?;
    let xml_ser_ctor = make_fn(
        scope,
        "XMLSerializer",
        0,
        N_XML_SERIALIZER_CTOR,
        function_proto,
        true,
    )?;
    def_gc(
        scope,
        xml_ser_ctor,
        "prototype",
        xml_ser_proto,
        false,
        false,
        false,
    )?;
    def_gc(
        scope,
        xml_ser_proto,
        "constructor",
        xml_ser_ctor,
        true,
        false,
        true,
    )?;
    def_gc(
        scope,
        cache,
        crate::exec::dom_parser::XML_SERIALIZER_PROTO_KEY,
        xml_ser_proto,
        false,
        false,
        false,
    )?;
    def_gc(
        scope,
        global,
        "XMLSerializer",
        xml_ser_ctor,
        true,
        false,
        true,
    )?;
    crate::exec::cssom::install_globals(
        scope,
        &crate::exec::cssom::CssomInstall {
            global,
            cache,
            object_proto,
            function_proto,
            event_target_proto,
            event_target_ctor,
            style_sheet_base_proto,
            style_sheet_proto,
            document_proto,
            shadow_root_proto,
            element_proto,
            html_element_proto,
        },
    )?;
    let array_proto = scope.handle_from_named_root::<JsCell>("array.proto")?;
    let find_html_proto = |target: &str| {
        HTML_INTERFACES
            .iter()
            .position(|entry| entry.name == target)
            .map(|idx| html_interface_protos[idx])
    };
    let find_html_ctor = |target: &str| {
        HTML_INTERFACES
            .iter()
            .position(|entry| entry.name == target)
            .and_then(|idx| html_interface_ctors[idx])
    };
    crate::exec::event_handlers::install(
        scope,
        global,
        html_element_proto,
        document_proto,
        shadow_root_proto,
        find_html_proto("HTMLBodyElement"),
        find_html_proto("HTMLFrameSetElement"),
        find_html_proto("HTMLImageElement"),
        find_html_ctor("HTMLImageElement"),
        html_option_proto,
        html_option_ctor,
        string_proto,
        function_proto,
    )?;
    crate::exec::observers::install(
        scope,
        global,
        cache,
        object_proto,
        array_proto,
        string_proto,
        function_proto,
    )?;
    crate::exec::navigation::install(
        scope,
        global,
        document_proto,
        cache,
        event_proto,
        event_ctor,
        hash_change_proto,
        object_proto,
        array_proto,
        string_proto,
        function_proto,
    )?;
    crate::exec::streams_blob::install(
        scope,
        global,
        cache,
        object_proto,
        array_proto,
        string_proto,
        function_proto,
    )?;
    crate::exec::fetch_api::install(
        scope,
        global,
        cache,
        object_proto,
        string_proto,
        function_proto,
    )?;
    crate::exec::xhr::install(
        scope,
        global,
        cache,
        string_proto,
        function_proto,
        event_target_proto,
        event_target_ctor,
        event_proto,
        event_ctor,
    )?;
    crate::exec::html_globals::install(
        scope,
        global,
        cache,
        string_proto,
        function_proto,
        event_proto,
        event_ctor,
    )?;
    crate::exec::web_platform::install(
        scope,
        global,
        cache,
        object_proto,
        string_proto,
        function_proto,
        event_target_proto,
        document_ctor,
        font_set_proto,
    )?;
    crate::exec::validation::install(
        scope,
        global,
        cache,
        object_proto,
        string_proto,
        function_proto,
    )?;
    // WHATWG HTML §2.6.5: reflected content attributes and state properties
    // of the existing HTML element interfaces.
    let proto_for = |name: &str| -> Option<Gc<'gc, JsCell>> {
        match name {
            "HTMLElement" => Some(html_element_proto),
            "HTMLDivElement" => Some(html_div_proto),
            "HTMLSpanElement" => Some(html_span_proto),
            "HTMLUnknownElement" => Some(html_unknown_proto),
            "HTMLFormElement" => Some(html_form_proto),
            "HTMLInputElement" => Some(html_input_proto),
            "HTMLTextAreaElement" => Some(html_textarea_proto),
            "HTMLButtonElement" => Some(html_button_proto),
            "HTMLSelectElement" => Some(html_select_proto),
            "HTMLOptionElement" => Some(html_option_proto),
            "HTMLFieldSetElement" => Some(html_fieldset_proto),
            _ => HTML_INTERFACES
                .iter()
                .position(|entry| entry.name == name)
                .map(|index| html_interface_protos[index]),
        }
    };
    for interface in crate::exec::validation::VALIDATION_INTERFACES {
        if let Some(proto) = proto_for(interface) {
            crate::exec::validation::install_members(
                scope,
                proto,
                object_proto,
                string_proto,
                function_proto,
            )?;
        }
    }
    crate::exec::forms_extra::install(
        scope,
        cache,
        object_proto,
        string_proto,
        function_proto,
        &proto_for,
    )?;
    crate::exec::media_extra::install(
        scope,
        global,
        cache,
        object_proto,
        string_proto,
        function_proto,
        event_target_proto,
        event_target_ctor,
        proto_for("HTMLMediaElement"),
        proto_for("HTMLTrackElement"),
    )?;
    // WHATWG HTML §7.5: the `Origin` platform object and `Origin.from`.
    crate::exec::origin::install(
        scope,
        global,
        cache,
        object_proto,
        string_proto,
        function_proto,
    )?;
    // WHATWG HTML §4.9.1, §4.9.5–§4.9.9: table construction and row/cell APIs.
    if let (Some(table_proto), Some(section_proto), Some(row_proto), Some(cell_proto)) = (
        proto_for("HTMLTableElement"),
        proto_for("HTMLTableSectionElement"),
        proto_for("HTMLTableRowElement"),
        proto_for("HTMLTableCellElement"),
    ) {
        crate::exec::tables::install(
            scope,
            table_proto,
            section_proto,
            row_proto,
            cell_proto,
            object_proto,
            string_proto,
            function_proto,
        )?;
    }
    if let Some(proto) = proto_for("HTMLElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[
                ("inert", REFLECT_BOOL, "inert", 0.0, true),
                (
                    "autocapitalize",
                    REFLECT_STRING,
                    "autocapitalize",
                    0.0,
                    true,
                ),
                ("autocorrect", REFLECT_STRING, "autocorrect", 0.0, true),
                ("enterKeyHint", REFLECT_STRING, "enterkeyhint", 0.0, true),
                ("inputMode", REFLECT_STRING, "inputmode", 0.0, true),
                (
                    "contentEditable",
                    REFLECT_STRING,
                    "contenteditable",
                    0.0,
                    true,
                ),
                ("popover", REFLECT_STRING, "popover", 0.0, true),
                (
                    "htmlCustomElementRegistry",
                    REFLECT_STRING,
                    "customelementregistry",
                    0.0,
                    true,
                ),
                ("autofocus", REFLECT_BOOL, "autofocus", 0.0, true),
                ("tabIndex", REFLECT_TAB_INDEX, "tabindex", 0.0, true),
            ],
        )?;
    }
    if let Some(proto) = proto_for("HTMLScriptElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[
                ("type", REFLECT_STRING, "type", 0.0, true),
                ("src", REFLECT_STRING, "src", 0.0, true),
                ("noModule", REFLECT_BOOL, "nomodule", 0.0, true),
                ("async", REFLECT_BOOL, "async", 0.0, true),
                ("defer", REFLECT_BOOL, "defer", 0.0, true),
                (
                    "crossOrigin",
                    REFLECT_NULLABLE_STRING,
                    "crossorigin",
                    0.0,
                    true,
                ),
                (
                    "referrerPolicy",
                    REFLECT_STRING,
                    "referrerpolicy",
                    0.0,
                    true,
                ),
                ("integrity", REFLECT_STRING, "integrity", 0.0, true),
                ("fetchPriority", REFLECT_STRING, "fetchpriority", 0.0, true),
                ("charset", REFLECT_STRING, "charset", 0.0, true),
                ("event", REFLECT_STRING, "event", 0.0, true),
                ("htmlFor", REFLECT_STRING, "for", 0.0, true),
            ],
        )?;
    }
    if let Some(proto) = proto_for("HTMLMetaElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[
                ("name", REFLECT_STRING, "name", 0.0, true),
                ("httpEquiv", REFLECT_STRING, "http-equiv", 0.0, true),
                ("content", REFLECT_STRING, "content", 0.0, true),
                ("media", REFLECT_STRING, "media", 0.0, true),
                ("scheme", REFLECT_STRING, "scheme", 0.0, true),
            ],
        )?;
    }
    if let Some(proto) = proto_for("HTMLLinkElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[
                ("as", REFLECT_STRING, "as", 0.0, true),
                ("charset", REFLECT_STRING, "charset", 0.0, true),
                (
                    "crossOrigin",
                    REFLECT_NULLABLE_STRING,
                    "crossorigin",
                    0.0,
                    true,
                ),
                ("disabled", REFLECT_BOOL, "disabled", 0.0, true),
                ("fetchPriority", REFLECT_STRING, "fetchpriority", 0.0, true),
                ("hreflang", REFLECT_STRING, "hreflang", 0.0, true),
                ("imageSizes", REFLECT_STRING, "imagesizes", 0.0, true),
                ("imageSrcset", REFLECT_STRING, "imagesrcset", 0.0, true),
                ("integrity", REFLECT_STRING, "integrity", 0.0, true),
                ("media", REFLECT_STRING, "media", 0.0, true),
                (
                    "referrerPolicy",
                    REFLECT_STRING,
                    "referrerpolicy",
                    0.0,
                    true,
                ),
                ("rel", REFLECT_STRING, "rel", 0.0, true),
                ("rev", REFLECT_STRING, "rev", 0.0, true),
                ("sizes", REFLECT_STRING, "sizes", 0.0, true),
                ("target", REFLECT_STRING, "target", 0.0, true),
                ("type", REFLECT_STRING, "type", 0.0, true),
            ],
        )?;
    }
    if let Some(proto) = proto_for("HTMLVideoElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[
                ("playsInline", REFLECT_BOOL, "playsinline", 0.0, true),
                ("poster", REFLECT_STRING, "poster", 0.0, true),
                ("width", REFLECT_NUMBER, "width", 0.0, true),
                ("height", REFLECT_NUMBER, "height", 0.0, true),
            ],
        )?;
    }
    if let Some(proto) = proto_for("HTMLImageElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[
                ("alt", REFLECT_STRING, "alt", 0.0, true),
                ("src", REFLECT_STRING, "src", 0.0, true),
                ("srcset", REFLECT_STRING, "srcset", 0.0, true),
                ("sizes", REFLECT_STRING, "sizes", 0.0, true),
                (
                    "crossOrigin",
                    REFLECT_NULLABLE_STRING,
                    "crossorigin",
                    0.0,
                    true,
                ),
                ("useMap", REFLECT_STRING, "usemap", 0.0, true),
                ("isMap", REFLECT_BOOL, "ismap", 0.0, true),
                ("controls", REFLECT_BOOL, "controls", 0.0, true),
                (
                    "referrerPolicy",
                    REFLECT_STRING,
                    "referrerpolicy",
                    0.0,
                    true,
                ),
                ("decoding", REFLECT_STRING, "decoding", 0.0, true),
                ("loading", REFLECT_STRING, "loading", 0.0, true),
                ("fetchPriority", REFLECT_STRING, "fetchpriority", 0.0, true),
                ("name", REFLECT_STRING, "name", 0.0, true),
                ("lowsrc", REFLECT_STRING, "lowsrc", 0.0, true),
                ("align", REFLECT_STRING, "align", 0.0, true),
                ("longDesc", REFLECT_STRING, "longdesc", 0.0, true),
                ("border", REFLECT_STRING, "border", 0.0, true),
                ("width", REFLECT_NUMBER, "width", 0.0, true),
                ("height", REFLECT_NUMBER, "height", 0.0, true),
                ("hspace", REFLECT_NUMBER, "hspace", 0.0, true),
                ("vspace", REFLECT_NUMBER, "vspace", 0.0, true),
                (
                    "currentSrc",
                    REFLECT_READONLY_ATTR_STRING,
                    "src",
                    0.0,
                    false,
                ),
            ],
        )?;
    }
    if let Some(proto) = proto_for("HTMLInputElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[
                ("accept", REFLECT_STRING, "accept", 0.0, true),
                ("alpha", REFLECT_BOOL, "alpha", 0.0, true),
                ("alt", REFLECT_STRING, "alt", 0.0, true),
                ("align", REFLECT_STRING, "align", 0.0, true),
                ("autocomplete", REFLECT_STRING, "autocomplete", 0.0, true),
                ("defaultChecked", REFLECT_BOOL, "checked", 0.0, true),
                ("defaultValue", REFLECT_STRING, "value", 0.0, true),
                ("dirName", REFLECT_STRING, "dirname", 0.0, true),
                ("formAction", REFLECT_STRING, "formaction", 0.0, true),
                ("formEnctype", REFLECT_STRING, "formenctype", 0.0, true),
                ("formMethod", REFLECT_STRING, "formmethod", 0.0, true),
                ("formNoValidate", REFLECT_BOOL, "formnovalidate", 0.0, true),
                ("formTarget", REFLECT_STRING, "formtarget", 0.0, true),
                ("height", REFLECT_NUMBER, "height", 0.0, true),
                ("hspace", REFLECT_NUMBER, "hspace", 0.0, true),
                ("max", REFLECT_STRING, "max", 0.0, true),
                ("maxLength", REFLECT_NUMBER, "maxlength", -1.0, true),
                ("min", REFLECT_STRING, "min", 0.0, true),
                ("minLength", REFLECT_NUMBER, "minlength", -1.0, true),
                ("multiple", REFLECT_BOOL, "multiple", 0.0, true),
                ("pattern", REFLECT_STRING, "pattern", 0.0, true),
                ("placeholder", REFLECT_STRING, "placeholder", 0.0, true),
                ("readOnly", REFLECT_BOOL, "readonly", 0.0, true),
                ("required", REFLECT_BOOL, "required", 0.0, true),
                ("size", REFLECT_NUMBER, "size", 20.0, true),
                ("src", REFLECT_STRING, "src", 0.0, true),
                ("step", REFLECT_STRING, "step", 0.0, true),
                ("switch", REFLECT_BOOL, "switch", 0.0, true),
                ("useMap", REFLECT_STRING, "usemap", 0.0, true),
                ("vspace", REFLECT_NUMBER, "vspace", 0.0, true),
                ("width", REFLECT_NUMBER, "width", 0.0, true),
                (
                    "indeterminate",
                    REFLECT_STATE_BOOL,
                    "__aeInputIndeterminate",
                    0.0,
                    true,
                ),
                (
                    "popoverTargetAction",
                    REFLECT_STRING,
                    "popovertargetaction",
                    0.0,
                    true,
                ),
            ],
        )?;
    }
    if let Some(proto) = proto_for("HTMLTextAreaElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[
                ("autocomplete", REFLECT_STRING, "autocomplete", 0.0, true),
                ("cols", REFLECT_NUMBER, "cols", 20.0, true),
                ("defaultValue", REFLECT_TEXT, "defaultvalue", 0.0, true),
                ("dirName", REFLECT_STRING, "dirname", 0.0, true),
                ("maxLength", REFLECT_NUMBER, "maxlength", -1.0, true),
                ("minLength", REFLECT_NUMBER, "minlength", -1.0, true),
                ("placeholder", REFLECT_STRING, "placeholder", 0.0, true),
                ("readOnly", REFLECT_BOOL, "readonly", 0.0, true),
                ("required", REFLECT_BOOL, "required", 0.0, true),
                ("rows", REFLECT_NUMBER, "rows", 2.0, true),
                ("wrap", REFLECT_STRING, "wrap", 0.0, true),
                ("textLength", REFLECT_TEXT_LENGTH, "value", 0.0, false),
            ],
        )?;
    }
    if let Some(proto) = proto_for("HTMLSelectElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[
                ("autocomplete", REFLECT_STRING, "autocomplete", 0.0, true),
                ("multiple", REFLECT_BOOL, "multiple", 0.0, true),
                ("required", REFLECT_BOOL, "required", 0.0, true),
                ("size", REFLECT_NUMBER, "size", 0.0, true),
            ],
        )?;
    }
    if let Some(proto) = proto_for("HTMLButtonElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[
                ("command", REFLECT_STRING, "command", 0.0, true),
                ("formAction", REFLECT_STRING, "formaction", 0.0, true),
                ("formEnctype", REFLECT_STRING, "formenctype", 0.0, true),
                ("formMethod", REFLECT_STRING, "formmethod", 0.0, true),
                ("formNoValidate", REFLECT_BOOL, "formnovalidate", 0.0, true),
                ("formTarget", REFLECT_STRING, "formtarget", 0.0, true),
                (
                    "popoverTargetAction",
                    REFLECT_STRING,
                    "popovertargetaction",
                    0.0,
                    true,
                ),
            ],
        )?;
    }
    if let Some(proto) = proto_for("HTMLObjectElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[
                ("align", REFLECT_STRING, "align", 0.0, true),
                ("archive", REFLECT_STRING, "archive", 0.0, true),
                ("border", REFLECT_STRING, "border", 0.0, true),
                ("code", REFLECT_STRING, "code", 0.0, true),
                ("codeBase", REFLECT_STRING, "codebase", 0.0, true),
                ("codeType", REFLECT_STRING, "codetype", 0.0, true),
                ("declare", REFLECT_BOOL, "declare", 0.0, true),
                ("height", REFLECT_STRING, "height", 0.0, true),
                ("hspace", REFLECT_NUMBER, "hspace", 0.0, true),
                ("name", REFLECT_STRING, "name", 0.0, true),
                ("standby", REFLECT_STRING, "standby", 0.0, true),
                ("type", REFLECT_STRING, "type", 0.0, true),
                ("useMap", REFLECT_STRING, "usemap", 0.0, true),
                ("vspace", REFLECT_NUMBER, "vspace", 0.0, true),
                ("width", REFLECT_STRING, "width", 0.0, true),
            ],
        )?;
    }
    if let Some(proto) = proto_for("HTMLIFrameElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[
                ("align", REFLECT_STRING, "align", 0.0, true),
                ("allow", REFLECT_STRING, "allow", 0.0, true),
                (
                    "allowFullscreen",
                    REFLECT_BOOL,
                    "allowfullscreen",
                    0.0,
                    true,
                ),
                ("frameBorder", REFLECT_STRING, "frameborder", 0.0, true),
                ("height", REFLECT_STRING, "height", 0.0, true),
                ("loading", REFLECT_STRING, "loading", 0.0, true),
                ("longDesc", REFLECT_STRING, "longdesc", 0.0, true),
                ("marginHeight", REFLECT_STRING, "marginheight", 0.0, true),
                ("marginWidth", REFLECT_STRING, "marginwidth", 0.0, true),
                ("name", REFLECT_STRING, "name", 0.0, true),
                (
                    "referrerPolicy",
                    REFLECT_STRING,
                    "referrerpolicy",
                    0.0,
                    true,
                ),
                ("scrolling", REFLECT_STRING, "scrolling", 0.0, true),
                ("srcdoc", REFLECT_STRING, "srcdoc", 0.0, true),
                ("width", REFLECT_STRING, "width", 0.0, true),
            ],
        )?;
    }
    if let Some(proto) = proto_for("HTMLTableElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[
                ("align", REFLECT_STRING, "align", 0.0, true),
                ("bgColor", REFLECT_STRING, "bgcolor", 0.0, true),
                ("border", REFLECT_STRING, "border", 0.0, true),
                ("cellPadding", REFLECT_STRING, "cellpadding", 0.0, true),
                ("cellSpacing", REFLECT_STRING, "cellspacing", 0.0, true),
                ("frame", REFLECT_STRING, "frame", 0.0, true),
                ("rules", REFLECT_STRING, "rules", 0.0, true),
                ("summary", REFLECT_STRING, "summary", 0.0, true),
                ("width", REFLECT_STRING, "width", 0.0, true),
            ],
        )?;
    }
    if let Some(proto) = proto_for("HTMLTableCellElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[
                ("abbr", REFLECT_STRING, "abbr", 0.0, true),
                ("align", REFLECT_STRING, "align", 0.0, true),
                ("axis", REFLECT_STRING, "axis", 0.0, true),
                ("bgColor", REFLECT_STRING, "bgcolor", 0.0, true),
                ("ch", REFLECT_STRING, "ch", 0.0, true),
                ("chOff", REFLECT_STRING, "charoff", 0.0, true),
                ("colSpan", REFLECT_NUMBER, "colspan", 1.0, true),
                ("headers", REFLECT_STRING, "headers", 0.0, true),
                ("height", REFLECT_STRING, "height", 0.0, true),
                ("noWrap", REFLECT_BOOL, "nowrap", 0.0, true),
                ("rowSpan", REFLECT_NUMBER, "rowspan", 1.0, true),
                ("scope", REFLECT_STRING, "scope", 0.0, true),
                ("vAlign", REFLECT_STRING, "valign", 0.0, true),
                ("width", REFLECT_STRING, "width", 0.0, true),
            ],
        )?;
    }
    if let Some(proto) = proto_for("HTMLTableSectionElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[
                ("align", REFLECT_STRING, "align", 0.0, true),
                ("ch", REFLECT_STRING, "char", 0.0, true),
                ("chOff", REFLECT_STRING, "charoff", 0.0, true),
                ("vAlign", REFLECT_STRING, "valign", 0.0, true),
            ],
        )?;
    }
    if let Some(proto) = proto_for("HTMLTableRowElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[
                ("align", REFLECT_STRING, "align", 0.0, true),
                ("bgColor", REFLECT_STRING, "bgcolor", 0.0, true),
                ("ch", REFLECT_STRING, "char", 0.0, true),
                ("chOff", REFLECT_STRING, "charoff", 0.0, true),
                ("vAlign", REFLECT_STRING, "valign", 0.0, true),
            ],
        )?;
    }
    if let Some(proto) = proto_for("HTMLTableColElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[
                ("align", REFLECT_STRING, "align", 0.0, true),
                ("ch", REFLECT_STRING, "char", 0.0, true),
                ("chOff", REFLECT_STRING, "charoff", 0.0, true),
                ("span", REFLECT_NUMBER, "span", 1.0, true),
                ("vAlign", REFLECT_STRING, "valign", 0.0, true),
                ("width", REFLECT_STRING, "width", 0.0, true),
            ],
        )?;
    }
    if let Some(proto) = proto_for("HTMLAnchorElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[
                ("charset", REFLECT_STRING, "charset", 0.0, true),
                ("coords", REFLECT_STRING, "coords", 0.0, true),
                ("download", REFLECT_STRING, "download", 0.0, true),
                ("hreflang", REFLECT_STRING, "hreflang", 0.0, true),
                ("name", REFLECT_STRING, "name", 0.0, true),
                ("ping", REFLECT_STRING, "ping", 0.0, true),
                (
                    "referrerPolicy",
                    REFLECT_STRING,
                    "referrerpolicy",
                    0.0,
                    true,
                ),
                ("rel", REFLECT_STRING, "rel", 0.0, true),
                ("rev", REFLECT_STRING, "rev", 0.0, true),
                ("shape", REFLECT_STRING, "shape", 0.0, true),
                ("target", REFLECT_STRING, "target", 0.0, true),
                ("text", REFLECT_TEXT, "text", 0.0, true),
                ("type", REFLECT_STRING, "type", 0.0, true),
            ],
        )?;
    }
    if let Some(proto) = proto_for("HTMLAreaElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[
                ("alt", REFLECT_STRING, "alt", 0.0, true),
                ("coords", REFLECT_STRING, "coords", 0.0, true),
                ("download", REFLECT_STRING, "download", 0.0, true),
                ("hreflang", REFLECT_STRING, "hreflang", 0.0, true),
                ("noHref", REFLECT_BOOL, "nohref", 0.0, true),
                ("ping", REFLECT_STRING, "ping", 0.0, true),
                (
                    "referrerPolicy",
                    REFLECT_STRING,
                    "referrerpolicy",
                    0.0,
                    true,
                ),
                ("rel", REFLECT_STRING, "rel", 0.0, true),
                ("shape", REFLECT_STRING, "shape", 0.0, true),
                ("target", REFLECT_STRING, "target", 0.0, true),
                ("type", REFLECT_STRING, "type", 0.0, true),
            ],
        )?;
    }
    if let Some(proto) = proto_for("HTMLFormElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[
                ("acceptCharset", REFLECT_STRING, "accept-charset", 0.0, true),
                ("action", REFLECT_STRING, "action", 0.0, true),
                ("autocomplete", REFLECT_STRING, "autocomplete", 0.0, true),
                ("encoding", REFLECT_STRING, "enctype", 0.0, true),
                ("enctype", REFLECT_STRING, "enctype", 0.0, true),
                ("method", REFLECT_STRING, "method", 0.0, true),
                ("name", REFLECT_STRING, "name", 0.0, true),
                ("noValidate", REFLECT_BOOL, "novalidate", 0.0, true),
                ("rel", REFLECT_STRING, "rel", 0.0, true),
                ("target", REFLECT_STRING, "target", 0.0, true),
            ],
        )?;
    }
    if let Some(proto) = proto_for("HTMLBodyElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[
                ("aLink", REFLECT_STRING, "alink", 0.0, true),
                ("background", REFLECT_STRING, "background", 0.0, true),
                ("bgColor", REFLECT_STRING, "bgcolor", 0.0, true),
                ("link", REFLECT_STRING, "link", 0.0, true),
                ("text", REFLECT_STRING, "text", 0.0, true),
                ("vLink", REFLECT_STRING, "vlink", 0.0, true),
            ],
        )?;
    }
    if let Some(proto) = proto_for("HTMLEmbedElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[
                ("align", REFLECT_STRING, "align", 0.0, true),
                ("height", REFLECT_STRING, "height", 0.0, true),
                ("hspace", REFLECT_NUMBER, "hspace", 0.0, true),
                ("name", REFLECT_STRING, "name", 0.0, true),
                ("src", REFLECT_STRING, "src", 0.0, true),
                ("type", REFLECT_STRING, "type", 0.0, true),
                ("vspace", REFLECT_NUMBER, "vspace", 0.0, true),
                ("width", REFLECT_STRING, "width", 0.0, true),
            ],
        )?;
    }
    if let Some(proto) = proto_for("HTMLSourceElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[
                ("height", REFLECT_NUMBER, "height", 0.0, true),
                ("media", REFLECT_STRING, "media", 0.0, true),
                ("sizes", REFLECT_STRING, "sizes", 0.0, true),
                ("src", REFLECT_STRING, "src", 0.0, true),
                ("srcset", REFLECT_STRING, "srcset", 0.0, true),
                ("type", REFLECT_STRING, "type", 0.0, true),
                ("width", REFLECT_NUMBER, "width", 0.0, true),
            ],
        )?;
    }
    if let Some(proto) = proto_for("HTMLTrackElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[
                ("default", REFLECT_BOOL, "default", 0.0, true),
                ("kind", REFLECT_STRING, "kind", 0.0, true),
                ("label", REFLECT_STRING, "label", 0.0, true),
                ("src", REFLECT_STRING, "src", 0.0, true),
                ("srclang", REFLECT_STRING, "srclang", 0.0, true),
            ],
        )?;
    }
    if let Some(proto) = proto_for("HTMLTemplateElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[
                ("htmlFor", REFLECT_STRING, "for", 0.0, true),
                (
                    "shadowRootMode",
                    REFLECT_STRING,
                    "shadowrootmode",
                    0.0,
                    true,
                ),
                (
                    "shadowRootDelegatesFocus",
                    REFLECT_BOOL,
                    "shadowrootdelegatesfocus",
                    0.0,
                    true,
                ),
                (
                    "shadowRootSerializable",
                    REFLECT_BOOL,
                    "shadowrootserializable",
                    0.0,
                    true,
                ),
                (
                    "shadowRootSlotAssignment",
                    REFLECT_STRING,
                    "shadowrootslotassignment",
                    0.0,
                    true,
                ),
                (
                    "shadowRootClonable",
                    REFLECT_BOOL,
                    "shadowrootclonable",
                    0.0,
                    true,
                ),
                (
                    "shadowRootCustomElementRegistry",
                    REFLECT_STRING,
                    "shadowrootcustomelementregistry",
                    0.0,
                    true,
                ),
            ],
        )?;
    }
    if let Some(proto) = proto_for("HTMLLabelElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[("htmlFor", REFLECT_STRING, "for", 0.0, true)],
        )?;
    }
    if let Some(proto) = proto_for("HTMLStyleElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[
                ("media", REFLECT_STRING, "media", 0.0, true),
                ("type", REFLECT_STRING, "type", 0.0, true),
            ],
        )?;
    }
    if let Some(proto) = proto_for("HTMLOutputElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[
                ("name", REFLECT_STRING, "name", 0.0, true),
                ("type", REFLECT_CONST_STRING, "output", 0.0, false),
                ("defaultValue", REFLECT_TEXT, "defaultvalue", 0.0, true),
                ("value", REFLECT_TEXT, "value", 0.0, true),
            ],
        )?;
    }
    if let Some(proto) = proto_for("HTMLFieldSetElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[("type", REFLECT_CONST_STRING, "fieldset", 0.0, false)],
        )?;
    }
    for (interface, specs) in [
        (
            "HTMLFrameElement",
            vec![
                ("name", REFLECT_STRING, "name"),
                ("scrolling", REFLECT_STRING, "scrolling"),
                ("src", REFLECT_STRING, "src"),
                ("frameBorder", REFLECT_STRING, "frameborder"),
                ("longDesc", REFLECT_STRING, "longdesc"),
                ("marginHeight", REFLECT_STRING, "marginheight"),
                ("marginWidth", REFLECT_STRING, "marginwidth"),
            ],
        ),
        (
            "HTMLFrameSetElement",
            vec![
                ("cols", REFLECT_STRING, "cols"),
                ("rows", REFLECT_STRING, "rows"),
            ],
        ),
        (
            "HTMLParamElement",
            vec![
                ("name", REFLECT_STRING, "name"),
                ("value", REFLECT_STRING, "value"),
                ("type", REFLECT_STRING, "type"),
                ("valueType", REFLECT_STRING, "valuetype"),
            ],
        ),
        (
            "HTMLFontElement",
            vec![
                ("color", REFLECT_STRING, "color"),
                ("face", REFLECT_STRING, "face"),
                ("size", REFLECT_STRING, "size"),
            ],
        ),
    ] {
        if let Some(proto) = proto_for(interface) {
            let specs: Vec<(&'static str, u32, &'static str, f64, bool)> = specs
                .into_iter()
                .map(|(name, kind, attr)| (name, kind, attr, 0.0, true))
                .collect();
            install_reflect_specs(scope, proto, function_proto, &specs)?;
        }
    }
    if let Some(proto) = proto_for("HTMLFrameElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[("noResize", REFLECT_BOOL, "noresize", 0.0, true)],
        )?;
    }
    if let Some(proto) = proto_for("HTMLOptionElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[
                ("defaultSelected", REFLECT_BOOL, "selected", 0.0, true),
                ("disabled", REFLECT_BOOL, "disabled", 0.0, true),
                ("label", REFLECT_STRING, "label", 0.0, true),
            ],
        )?;
    }
    if let Some(proto) = proto_for("HTMLProgressElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[
                ("max", REFLECT_NUMBER, "max", 1.0, true),
                ("value", REFLECT_NUMBER, "value", 0.0, true),
            ],
        )?;
    }
    if let Some(proto) = proto_for("HTMLOListElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[
                ("compact", REFLECT_BOOL, "compact", 0.0, true),
                ("reversed", REFLECT_BOOL, "reversed", 0.0, true),
                ("start", REFLECT_NUMBER, "start", 1.0, true),
                ("type", REFLECT_STRING, "type", 0.0, true),
            ],
        )?;
    }
    if let Some(proto) = proto_for("HTMLUListElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[
                ("compact", REFLECT_BOOL, "compact", 0.0, true),
                ("type", REFLECT_STRING, "type", 0.0, true),
            ],
        )?;
    }
    if let Some(proto) = proto_for("HTMLLIElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[
                ("type", REFLECT_STRING, "type", 0.0, true),
                ("value", REFLECT_NUMBER, "value", 0.0, true),
            ],
        )?;
    }
    if let Some(proto) = proto_for("HTMLModElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[
                ("cite", REFLECT_STRING, "cite", 0.0, true),
                ("dateTime", REFLECT_STRING, "datetime", 0.0, true),
            ],
        )?;
    }
    if let Some(proto) = proto_for("HTMLHtmlElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[("version", REFLECT_STRING, "version", 0.0, true)],
        )?;
    }
    if let Some(proto) = proto_for("HTMLTitleElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[("text", REFLECT_TEXT, "text", 0.0, true)],
        )?;
    }
    if let Some(proto) = proto_for("HTMLBaseElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[("target", REFLECT_STRING, "target", 0.0, true)],
        )?;
    }
    if let Some(proto) = proto_for("HTMLHeadingElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[("align", REFLECT_STRING, "align", 0.0, true)],
        )?;
    }
    if let Some(proto) = proto_for("HTMLParagraphElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[("align", REFLECT_STRING, "align", 0.0, true)],
        )?;
    }
    if let Some(proto) = proto_for("HTMLDivElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[("align", REFLECT_STRING, "align", 0.0, true)],
        )?;
    }
    if let Some(proto) = proto_for("HTMLTableCaptionElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[("align", REFLECT_STRING, "align", 0.0, true)],
        )?;
    }
    if let Some(proto) = proto_for("HTMLPreElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[("width", REFLECT_NUMBER, "width", 0.0, true)],
        )?;
    }
    if let Some(proto) = proto_for("HTMLQuoteElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[("cite", REFLECT_STRING, "cite", 0.0, true)],
        )?;
    }
    if let Some(proto) = proto_for("HTMLDataElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[("value", REFLECT_STRING, "value", 0.0, true)],
        )?;
    }
    if let Some(proto) = proto_for("HTMLTimeElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[("dateTime", REFLECT_STRING, "datetime", 0.0, true)],
        )?;
    }
    if let Some(proto) = proto_for("HTMLBRElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[("clear", REFLECT_STRING, "clear", 0.0, true)],
        )?;
    }
    if let Some(proto) = proto_for("HTMLHRElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[
                ("align", REFLECT_STRING, "align", 0.0, true),
                ("color", REFLECT_STRING, "color", 0.0, true),
                ("noShade", REFLECT_BOOL, "noshade", 0.0, true),
                ("size", REFLECT_STRING, "size", 0.0, true),
                ("width", REFLECT_STRING, "width", 0.0, true),
            ],
        )?;
    }
    if let Some(proto) = proto_for("HTMLMediaElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[
                ("error", REFLECT_STATE_OBJECT, "__aeMediaError", 0.0, false),
                ("src", REFLECT_STRING, "src", 0.0, true),
                (
                    "srcObject",
                    REFLECT_STATE_OBJECT,
                    "__aeMediaSrcObject",
                    0.0,
                    true,
                ),
                (
                    "currentSrc",
                    REFLECT_READONLY_ATTR_STRING,
                    "src",
                    0.0,
                    false,
                ),
                (
                    "crossOrigin",
                    REFLECT_NULLABLE_STRING,
                    "crossorigin",
                    0.0,
                    true,
                ),
                ("preload", REFLECT_STRING, "preload", 0.0, true),
                ("loading", REFLECT_STRING, "loading", 0.0, true),
                ("autoplay", REFLECT_BOOL, "autoplay", 0.0, true),
                ("loop", REFLECT_BOOL, "loop", 0.0, true),
                ("controls", REFLECT_BOOL, "controls", 0.0, true),
                ("defaultMuted", REFLECT_BOOL, "muted", 0.0, true),
                (
                    "defaultPlaybackRate",
                    REFLECT_STATE_NUMBER,
                    "__aeMediaDefaultRate",
                    1.0,
                    true,
                ),
                (
                    "preservesPitch",
                    REFLECT_STATE_BOOL,
                    "__aeMediaPreservesPitch",
                    1.0,
                    true,
                ),
                ("paused", REFLECT_STATE_BOOL, "__aeMediaPaused", 1.0, false),
                (
                    "muted",
                    REFLECT_STATE_ATTR_BOOL,
                    "__aeMediaMuted|muted",
                    0.0,
                    true,
                ),
                (
                    "currentTime",
                    REFLECT_STATE_NUMBER,
                    "__aeMediaTime",
                    0.0,
                    true,
                ),
                ("volume", REFLECT_STATE_NUMBER, "__aeMediaVol", 1.0, true),
                (
                    "playbackRate",
                    REFLECT_STATE_NUMBER,
                    "__aeMediaRate",
                    1.0,
                    true,
                ),
                ("readyState", REFLECT_CONST_NUMBER, "", 0.0, false),
                ("networkState", REFLECT_CONST_NUMBER, "", 0.0, false),
                ("ended", REFLECT_CONST_BOOL, "", 0.0, false),
                ("duration", REFLECT_CONST_NUMBER, "", f64::NAN, false),
                ("seeking", REFLECT_CONST_BOOL, "", 0.0, false),
            ],
        )?;
    }

    crate::exec::element_extra::install(
        scope,
        element_proto,
        character_data_proto,
        shadow_root_proto,
        html_element_proto,
        object_proto,
        string_proto,
        function_proto,
    )?;
    crate::exec::html_stream::install(
        scope,
        element_proto,
        character_data_proto,
        shadow_root_proto,
        object_proto,
        string_proto,
        function_proto,
    )?;
    let script_ctor = HTML_INTERFACES
        .iter()
        .position(|entry| entry.name == "HTMLScriptElement")
        .and_then(|index| html_interface_ctors[index]);
    crate::exec::misc_extra::install(
        scope,
        global,
        cache,
        proto_for("HTMLInputElement"),
        proto_for("HTMLImageElement"),
        proto_for("HTMLVideoElement"),
        proto_for("HTMLLegendElement"),
        proto_for("HTMLScriptElement"),
        script_ctor,
        object_proto,
        string_proto,
        function_proto,
    )?;
    crate::exec::data_transfer::install(
        scope,
        global,
        cache,
        object_proto,
        string_proto,
        function_proto,
        Some(drag_event_proto),
    )?;
    if let Some(marquee_proto) = proto_for("HTMLMarqueeElement") {
        crate::exec::marquee::install(
            scope,
            marquee_proto,
            object_proto,
            string_proto,
            function_proto,
        )?;
    }
    crate::exec::document_extra::install(
        scope,
        document_proto,
        document_ctor,
        object_proto,
        string_proto,
        function_proto,
    )?;
    crate::exec::window_extra::install(
        scope,
        global,
        cache,
        object_proto,
        string_proto,
        function_proto,
    )?;
    crate::exec::indexeddb::install(
        scope,
        global,
        cache,
        object_proto,
        string_proto,
        function_proto,
        event_target_proto,
        event_target_ctor,
        event_proto,
        event_ctor,
    )?;
    let installed_storage = install_web_storage(scope)?;
    Ok(InstalledDom {
        document: scope.root(document)?,
        cache: scope.root(cache)?,
        node_proto: scope.root(node_proto)?,
        element_proto: scope.root(element_proto)?,
        html_element_proto: scope.root(html_element_proto)?,
        html_div_proto: scope.root(html_div_proto)?,
        html_span_proto: scope.root(html_span_proto)?,
        html_unknown_proto: scope.root(html_unknown_proto)?,
        html_interfaces,
        character_data_proto: scope.root(character_data_proto)?,
        text_proto: scope.root(text_proto)?,
        document_proto: scope.root(document_proto)?,
        fragment_proto: scope.root(fragment_proto)?,
        shadow_root_proto: scope.root(shadow_root_proto)?,
        style_sheet_list_proto: scope.root(style_sheet_list_proto)?,
        style_sheet_proto: scope.root(style_sheet_proto)?,
        comment_proto: scope.root(comment_proto)?,
        doctype_proto: scope.root(doctype_proto)?,
        token_list_proto: scope.root(token_list_proto)?,
        token_list_cache: scope.root(token_list_cache)?,
        implementation_proto: scope.root(implementation_proto)?,
        implementation: scope.root(implementation)?,
        mutation_observer_proto: scope.root(mutation_observer_proto)?,
        mutation_record_proto: scope.root(mutation_record_proto)?,
        observers: scope.root(observers)?,
        range_proto: scope.root(range_proto)?,
        range_cache: scope.root(range_cache)?,
        static_range_proto: scope.root(static_range_proto)?,
        node_iterator_proto: scope.root(node_iterator_proto)?,
        parser_proto: scope.root(parser_proto)?,
        rect_list_proto: scope.root(rect_list_proto)?,
        node_list_proto: scope.root(node_list_proto)?,
        html_collection_proto: scope.root(html_collection_proto)?,
        html_options_collection_proto: scope
            .root(installed_collections.html_options_collection_proto)?,
        html_all_collection_proto: scope.root(installed_collections.html_all_collection_proto)?,
        radio_node_list_proto: scope.root(installed_collections.radio_node_list_proto)?,
        string_list_proto: scope.root(installed_collections.string_list_proto)?,
        tree_walker_proto: scope.root(tree_walker_proto)?,
        html_form_proto: scope.root(html_form_proto)?,
        html_form_controls_proto: scope.root(html_form_controls_proto)?,
        html_input_proto: scope.root(html_input_proto)?,
        html_textarea_proto: scope.root(html_textarea_proto)?,
        html_select_proto: scope.root(html_select_proto)?,
        html_option_proto: scope.root(html_option_proto)?,
        html_button_proto: scope.root(html_button_proto)?,
        html_fieldset_proto: scope.root(html_fieldset_proto)?,
        form_data_proto: scope.root(form_data_proto)?,
        web_storage_local: installed_storage.local,
        web_storage_session: installed_storage.session,
        attr_proto: scope.root(attr_proto)?,
        named_node_map_proto: scope.root(named_node_map_proto)?,
        string_map_proto: scope.root(string_map_proto)?,
        style_proto: scope.root(style_proto)?,
        event_proto: scope.root(event_proto)?,
        custom_event_proto: scope.root(custom_event_proto)?,
        ui_event_proto: scope.root(ui_event_proto)?,
        focus_event_proto: scope.root(focus_event_proto)?,
        mouse_event_proto: scope.root(mouse_event_proto)?,
        wheel_event_proto: scope.root(wheel_event_proto)?,
        keyboard_event_proto: scope.root(keyboard_event_proto)?,
        composition_event_proto: scope.root(composition_event_proto)?,
        input_event_proto: scope.root(input_event_proto)?,
        error_event_proto: scope.root(error_event_proto)?,
        touch_event_proto: scope.root(touch_event_proto)?,
        pi_proto: scope.root(pi_proto)?,
        transition_event_proto: scope.root(transition_event_proto)?,
        animation_event_proto: scope.root(animation_event_proto)?,
        before_unload_proto: scope.root(before_unload_proto)?,
        drag_event_proto: scope.root(drag_event_proto)?,
        hash_change_proto: scope.root(hash_change_proto)?,
        message_event_proto: scope.root(message_event_proto)?,
        storage_event_proto: scope.root(storage_event_proto)?,
        text_event_proto: scope.root(text_event_proto)?,
        device_motion_proto: scope.root(device_motion_proto)?,
        device_orientation_proto: scope.root(device_orientation_proto)?,
        xml_document_proto: scope.root(xml_document_proto)?,
        event_target_proto: scope.root(event_target_proto)?,
        dom_exception_proto: scope.root(dom_exception_proto)?,
        listeners: scope.root(listeners)?,
        last_error: scope.root(last_error)?,
        click_in_progress: scope.root(click_in_progress)?,
        event_handlers: scope.root(event_handlers)?,
    })
}
