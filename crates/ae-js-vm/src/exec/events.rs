//! Additional WHATWG HTML event interfaces and legacy event APIs.
//!
//! Spec: WHATWG HTML §7.3.2 (`MessageEvent`), §7.4.2 (`BeforeUnloadEvent`
//! already present), §7.4.3 (`PageTransitionEvent`), §7.4.4 (`PageSwapEvent`),
//! §7.4.5 (`PageRevealEvent`), §9.3.2 (`StorageEvent`), §4.10.4.2
//! (`SubmitEvent`), §4.10.21.2 (`FormDataEvent`), §4.11 (`CommandEvent`,
//! `ToggleEvent`), and HTML media `TrackEvent`. Legacy `Document`/`Window`
//! `captureEvents()`/`releaseEvents()` (HTML §7.2/§7.3) are deprecated no-ops.
//!
//! Each interface is an `Event` subclass with a real constructor, hidden slots
//! for its initialized attributes, and Web IDL receiver brand checks. The
//! `MessageEvent` and `StorageEvent` members complete the existing interfaces
//! and their legacy `init*Event` operations.

use ae_gc::{Gc, GcError, GcScope};

use super::dom_event::FLAG_DISPATCHING;
use super::exec_run::fail_gc;
use super::{CallMode, Fail, Interp, Val, host};
use crate::cell::{JsCell, KIND_DOM_EVENT_TARGET, KIND_DOM_NODE, KIND_WEB_STORAGE};
use crate::native::{
    DOM_CACHE_ROOT, Method, apply_new_target, def_brand, def_constructible_interface,
    def_dom_attribute, def_gc, install_enumerable, ordinary, set_proto,
};

pub(crate) const N_TOGGLE_EVENT_CTOR: u32 = 5300;
pub(crate) const N_TOGGLE_OLD_STATE: u32 = 5301;
pub(crate) const N_TOGGLE_NEW_STATE: u32 = 5302;
pub(crate) const N_TOGGLE_SOURCE: u32 = 5303;
pub(crate) const N_SUBMIT_EVENT_CTOR: u32 = 5304;
pub(crate) const N_SUBMIT_SUBMITTER: u32 = 5305;
pub(crate) const N_FORMDATA_EVENT_CTOR: u32 = 5306;
pub(crate) const N_FORMDATA_EVENT_FORMDATA: u32 = 5307;
pub(crate) const N_COMMAND_EVENT_CTOR: u32 = 5308;
pub(crate) const N_COMMAND_SOURCE: u32 = 5309;
pub(crate) const N_COMMAND_VALUE: u32 = 5310;
pub(crate) const N_PAGE_TRANSITION_EVENT_CTOR: u32 = 5311;
pub(crate) const N_PAGE_TRANSITION_PERSISTED: u32 = 5312;
pub(crate) const N_PAGE_REVEAL_EVENT_CTOR: u32 = 5313;
pub(crate) const N_PAGE_REVEAL_VIEW_TRANSITION: u32 = 5314;
pub(crate) const N_PAGE_SWAP_EVENT_CTOR: u32 = 5315;
pub(crate) const N_PAGE_SWAP_ACTIVATION: u32 = 5316;
pub(crate) const N_PAGE_SWAP_VIEW_TRANSITION: u32 = 5317;
pub(crate) const N_TRACK_EVENT_CTOR: u32 = 5318;
pub(crate) const N_TRACK_EVENT_TRACK: u32 = 5319;
/// `StorageEvent` constructor (WHATWG HTML §9.3.2).
pub(crate) const N_STORAGE_EVENT_CTOR: u32 = 5320;
pub(crate) const N_STORAGE_EVENT_KEY: u32 = 5321;
pub(crate) const N_STORAGE_EVENT_OLD_VALUE: u32 = 5322;
pub(crate) const N_STORAGE_EVENT_NEW_VALUE: u32 = 5323;
pub(crate) const N_STORAGE_EVENT_URL: u32 = 5324;
pub(crate) const N_STORAGE_EVENT_AREA: u32 = 5325;
pub(crate) const N_STORAGE_EVENT_INIT: u32 = 5326;
/// `MessageEvent.origin` (WHATWG HTML §7.3.2).
pub(crate) const N_MESSAGE_EVENT_ORIGIN: u32 = 5327;
pub(crate) const N_MESSAGE_EVENT_LAST_ID: u32 = 5328;
pub(crate) const N_MESSAGE_EVENT_SOURCE: u32 = 5329;
pub(crate) const N_MESSAGE_EVENT_PORTS: u32 = 5330;
pub(crate) const N_MESSAGE_EVENT_INIT: u32 = 5331;
pub(crate) const N_CAPTURE_EVENTS: u32 = 5332;
pub(crate) const N_RELEASE_EVENTS: u32 = 5333;

const KEY_TOGGLE_PROTO: &str = "events.toggle.proto";
const KEY_SUBMIT_PROTO: &str = "events.submit.proto";
const KEY_FORMDATA_PROTO: &str = "events.formdata.proto";
const KEY_COMMAND_PROTO: &str = "events.command.proto";
const KEY_PAGE_TRANSITION_PROTO: &str = "events.pageTransition.proto";
const KEY_PAGE_REVEAL_PROTO: &str = "events.pageReveal.proto";
const KEY_PAGE_SWAP_PROTO: &str = "events.pageSwap.proto";
const KEY_TRACK_PROTO: &str = "events.track.proto";
const KEY_MESSAGE_PROTO: &str = "events.message.proto";
const KEY_STORAGE_PROTO: &str = "events.storage.proto";

const H_OLD_STATE: &str = "\0oldState";
const H_NEW_STATE: &str = "\0newState";
const H_SOURCE: &str = "\0source";
const H_SUBMITTER: &str = "\0submitter";
const H_FORMDATA: &str = "\0formData";
const H_COMMAND: &str = "\0command";
const H_PERSISTED: &str = "\0persisted";
const H_VIEW_TRANSITION: &str = "\0viewTransition";
const H_ACTIVATION: &str = "\0activation";
const H_TRACK: &str = "\0track";
const H_KEY: &str = "\0key";
const H_OLD_VALUE: &str = "\0oldValue";
const H_NEW_VALUE: &str = "\0newValue";
const H_URL: &str = "\0url";
const H_STORAGE_AREA: &str = "\0storageArea";
const H_ORIGIN: &str = "\0origin";
const H_LAST_EVENT_ID: &str = "\0lastEventId";
const H_PORTS: &str = "\0ports";

const HTML_NAMESPACE_URI: &str = "http://www.w3.org/1999/xhtml";

/// Whether `id` belongs to this event extension module.
pub(crate) fn owns(id: u32) -> bool {
    (N_TOGGLE_EVENT_CTOR..=N_RELEASE_EVENTS).contains(&id)
}

/// Dispatches the event-extension native calls.
pub(crate) fn call<'gc>(
    vm: &mut Interp<'gc>,
    id: u32,
    this: Val<'gc>,
    args: &[Val<'gc>],
    new_target: Val<'gc>,
    construct: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    let arg = |index: usize| args.get(index).copied().unwrap_or_else(Val::undef);
    match id {
        N_TOGGLE_EVENT_CTOR => {
            vm.toggle_event_constructor(arg(0), arg(1), args.len(), new_target, construct)
        }
        N_TOGGLE_OLD_STATE => vm.event_hidden_text(this, H_OLD_STATE),
        N_TOGGLE_NEW_STATE => vm.event_hidden_text(this, H_NEW_STATE),
        N_TOGGLE_SOURCE | N_COMMAND_SOURCE => vm.event_hidden_nullable(this, H_SOURCE),
        N_SUBMIT_EVENT_CTOR => {
            vm.submit_event_constructor(arg(0), arg(1), args.len(), new_target, construct)
        }
        N_SUBMIT_SUBMITTER => vm.event_hidden_nullable(this, H_SUBMITTER),
        N_FORMDATA_EVENT_CTOR => {
            vm.formdata_event_constructor(arg(0), arg(1), args.len(), new_target, construct)
        }
        N_FORMDATA_EVENT_FORMDATA => vm.event_hidden_nullable(this, H_FORMDATA),
        N_COMMAND_EVENT_CTOR => {
            vm.command_event_constructor(arg(0), arg(1), args.len(), new_target, construct)
        }
        N_COMMAND_VALUE => vm.event_hidden_text(this, H_COMMAND),
        N_PAGE_TRANSITION_EVENT_CTOR => {
            vm.page_transition_event_constructor(arg(0), arg(1), args.len(), new_target, construct)
        }
        N_PAGE_TRANSITION_PERSISTED => vm.event_hidden_bool(this, H_PERSISTED),
        N_PAGE_REVEAL_EVENT_CTOR => {
            vm.page_reveal_event_constructor(arg(0), arg(1), args.len(), new_target, construct)
        }
        N_PAGE_REVEAL_VIEW_TRANSITION | N_PAGE_SWAP_VIEW_TRANSITION => {
            vm.event_hidden_nullable(this, H_VIEW_TRANSITION)
        }
        N_PAGE_SWAP_EVENT_CTOR => {
            vm.page_swap_event_constructor(arg(0), arg(1), args.len(), new_target, construct)
        }
        N_PAGE_SWAP_ACTIVATION => vm.event_hidden_nullable(this, H_ACTIVATION),
        N_TRACK_EVENT_CTOR => {
            vm.track_event_constructor(arg(0), arg(1), args.len(), new_target, construct)
        }
        N_TRACK_EVENT_TRACK => vm.event_hidden_nullable(this, H_TRACK),
        N_STORAGE_EVENT_CTOR => {
            vm.storage_event_constructor(arg(0), arg(1), args.len(), new_target, construct)
        }
        N_STORAGE_EVENT_KEY => vm.event_hidden_nullable_string(this, H_KEY),
        N_STORAGE_EVENT_OLD_VALUE => vm.event_hidden_nullable_string(this, H_OLD_VALUE),
        N_STORAGE_EVENT_NEW_VALUE => vm.event_hidden_nullable_string(this, H_NEW_VALUE),
        N_STORAGE_EVENT_URL => vm.event_hidden_text(this, H_URL),
        N_STORAGE_EVENT_AREA => vm.event_hidden_nullable(this, H_STORAGE_AREA),
        N_STORAGE_EVENT_INIT => vm.storage_event_init(this, args),
        N_MESSAGE_EVENT_ORIGIN => vm.event_hidden_text(this, H_ORIGIN),
        N_MESSAGE_EVENT_LAST_ID => vm.event_hidden_text(this, H_LAST_EVENT_ID),
        N_MESSAGE_EVENT_SOURCE => vm.event_hidden_nullable(this, H_SOURCE),
        N_MESSAGE_EVENT_PORTS => vm.message_event_ports(this),
        N_MESSAGE_EVENT_INIT => vm.message_event_init(this, args),
        N_CAPTURE_EVENTS | N_RELEASE_EVENTS => {
            let global = vm.window_object()?;
            if !vm.same_value(this, global)? {
                let _ = vm.dom_document_handle(this)?;
            }
            Ok(Val::undef())
        }
        _ => Err(host("unknown event extension native id")),
    }
}

/// Installs the additional event interfaces, prototype members, and legacy
/// no-op event methods.
#[allow(clippy::too_many_arguments)]
pub(crate) fn install<'gc>(
    scope: &mut GcScope<'gc>,
    global: Gc<'gc, JsCell>,
    cache: Gc<'gc, JsCell>,
    object_proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
    event_proto: Gc<'gc, JsCell>,
    event_ctor: Gc<'gc, JsCell>,
    document_proto: Gc<'gc, JsCell>,
    window_proto: Gc<'gc, JsCell>,
    message_event_proto: Gc<'gc, JsCell>,
    storage_event_proto: Gc<'gc, JsCell>,
) -> Result<(), GcError> {
    // Store the existing MessageEvent/StorageEvent prototypes so their
    // constructors allocate instances with the interface prototype.
    def_gc(
        scope,
        cache,
        KEY_MESSAGE_PROTO,
        message_event_proto,
        false,
        false,
        false,
    )?;
    def_gc(
        scope,
        cache,
        KEY_STORAGE_PROTO,
        storage_event_proto,
        false,
        false,
        false,
    )?;

    // Complete MessageEvent (WHATWG HTML §7.3.2).
    for (key, id) in [
        ("origin", N_MESSAGE_EVENT_ORIGIN),
        ("lastEventId", N_MESSAGE_EVENT_LAST_ID),
        ("source", N_MESSAGE_EVENT_SOURCE),
        ("ports", N_MESSAGE_EVENT_PORTS),
    ] {
        def_dom_attribute(scope, message_event_proto, key, id, function_proto)?;
    }
    install_enumerable(
        scope,
        message_event_proto,
        object_proto,
        string_proto,
        function_proto,
        &[Method {
            name: "initMessageEvent",
            id: N_MESSAGE_EVENT_INIT,
            length: 1,
        }],
    )?;

    // Complete StorageEvent (WHATWG HTML §9.3.2).
    for (key, id) in [
        ("key", N_STORAGE_EVENT_KEY),
        ("oldValue", N_STORAGE_EVENT_OLD_VALUE),
        ("newValue", N_STORAGE_EVENT_NEW_VALUE),
        ("url", N_STORAGE_EVENT_URL),
        ("storageArea", N_STORAGE_EVENT_AREA),
    ] {
        def_dom_attribute(scope, storage_event_proto, key, id, function_proto)?;
    }
    install_enumerable(
        scope,
        storage_event_proto,
        object_proto,
        string_proto,
        function_proto,
        &[Method {
            name: "initStorageEvent",
            id: N_STORAGE_EVENT_INIT,
            length: 1,
        }],
    )?;

    declare_event(
        scope,
        global,
        cache,
        event_proto,
        event_ctor,
        object_proto,
        string_proto,
        function_proto,
        EventSpec {
            name: "ToggleEvent",
            key: KEY_TOGGLE_PROTO,
            ctor_id: N_TOGGLE_EVENT_CTOR,
            length: 1,
            attrs: &[
                ("oldState", N_TOGGLE_OLD_STATE),
                ("newState", N_TOGGLE_NEW_STATE),
                ("source", N_TOGGLE_SOURCE),
            ],
            methods: &[],
        },
    )?;
    declare_event(
        scope,
        global,
        cache,
        event_proto,
        event_ctor,
        object_proto,
        string_proto,
        function_proto,
        EventSpec {
            name: "SubmitEvent",
            key: KEY_SUBMIT_PROTO,
            ctor_id: N_SUBMIT_EVENT_CTOR,
            length: 1,
            attrs: &[("submitter", N_SUBMIT_SUBMITTER)],
            methods: &[],
        },
    )?;
    declare_event(
        scope,
        global,
        cache,
        event_proto,
        event_ctor,
        object_proto,
        string_proto,
        function_proto,
        EventSpec {
            name: "FormDataEvent",
            key: KEY_FORMDATA_PROTO,
            ctor_id: N_FORMDATA_EVENT_CTOR,
            length: 2,
            attrs: &[("formData", N_FORMDATA_EVENT_FORMDATA)],
            methods: &[],
        },
    )?;
    declare_event(
        scope,
        global,
        cache,
        event_proto,
        event_ctor,
        object_proto,
        string_proto,
        function_proto,
        EventSpec {
            name: "CommandEvent",
            key: KEY_COMMAND_PROTO,
            ctor_id: N_COMMAND_EVENT_CTOR,
            length: 1,
            attrs: &[("source", N_COMMAND_SOURCE), ("command", N_COMMAND_VALUE)],
            methods: &[],
        },
    )?;
    declare_event(
        scope,
        global,
        cache,
        event_proto,
        event_ctor,
        object_proto,
        string_proto,
        function_proto,
        EventSpec {
            name: "PageTransitionEvent",
            key: KEY_PAGE_TRANSITION_PROTO,
            ctor_id: N_PAGE_TRANSITION_EVENT_CTOR,
            length: 1,
            attrs: &[("persisted", N_PAGE_TRANSITION_PERSISTED)],
            methods: &[],
        },
    )?;
    declare_event(
        scope,
        global,
        cache,
        event_proto,
        event_ctor,
        object_proto,
        string_proto,
        function_proto,
        EventSpec {
            name: "PageRevealEvent",
            key: KEY_PAGE_REVEAL_PROTO,
            ctor_id: N_PAGE_REVEAL_EVENT_CTOR,
            length: 1,
            attrs: &[("viewTransition", N_PAGE_REVEAL_VIEW_TRANSITION)],
            methods: &[],
        },
    )?;
    declare_event(
        scope,
        global,
        cache,
        event_proto,
        event_ctor,
        object_proto,
        string_proto,
        function_proto,
        EventSpec {
            name: "PageSwapEvent",
            key: KEY_PAGE_SWAP_PROTO,
            ctor_id: N_PAGE_SWAP_EVENT_CTOR,
            length: 1,
            attrs: &[
                ("activation", N_PAGE_SWAP_ACTIVATION),
                ("viewTransition", N_PAGE_SWAP_VIEW_TRANSITION),
            ],
            methods: &[],
        },
    )?;
    declare_event(
        scope,
        global,
        cache,
        event_proto,
        event_ctor,
        object_proto,
        string_proto,
        function_proto,
        EventSpec {
            name: "TrackEvent",
            key: KEY_TRACK_PROTO,
            ctor_id: N_TRACK_EVENT_CTOR,
            length: 1,
            attrs: &[("track", N_TRACK_EVENT_TRACK)],
            methods: &[],
        },
    )?;

    // Legacy `Document.captureEvents` / `releaseEvents` and Window equivalents
    // (WHATWG HTML §7.2/§7.3): deprecated no-ops.
    install_enumerable(
        scope,
        document_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "captureEvents",
                id: N_CAPTURE_EVENTS,
                length: 0,
            },
            Method {
                name: "releaseEvents",
                id: N_RELEASE_EVENTS,
                length: 0,
            },
        ],
    )?;
    install_enumerable(
        scope,
        window_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "captureEvents",
                id: N_CAPTURE_EVENTS,
                length: 0,
            },
            Method {
                name: "releaseEvents",
                id: N_RELEASE_EVENTS,
                length: 0,
            },
        ],
    )?;
    Ok(())
}

struct EventSpec<'a> {
    name: &'a str,
    key: &'a str,
    ctor_id: u32,
    length: u32,
    attrs: &'a [(&'a str, u32)],
    methods: &'a [Method],
}

#[allow(clippy::too_many_arguments)]
fn declare_event<'gc>(
    scope: &mut GcScope<'gc>,
    global: Gc<'gc, JsCell>,
    cache: Gc<'gc, JsCell>,
    event_proto: Gc<'gc, JsCell>,
    event_ctor: Gc<'gc, JsCell>,
    object_proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
    spec: EventSpec<'_>,
) -> Result<(), GcError> {
    let proto = ordinary(scope)?;
    set_proto(scope, proto, event_proto)?;
    for (key, id) in spec.attrs {
        def_dom_attribute(scope, proto, key, *id, function_proto)?;
    }
    if !spec.methods.is_empty() {
        install_enumerable(
            scope,
            proto,
            object_proto,
            string_proto,
            function_proto,
            spec.methods,
        )?;
    }
    def_brand(scope, proto, string_proto, spec.name)?;
    let ctor = def_constructible_interface(
        scope,
        spec.name,
        spec.length,
        spec.ctor_id,
        proto,
        function_proto,
        Some(event_ctor),
    )?;
    def_gc(scope, cache, spec.key, proto, false, false, false)?;
    def_gc(scope, global, spec.name, ctor, true, false, true)?;
    Ok(())
}

impl<'gc> Interp<'gc> {
    fn event_proto_cell(&mut self, key: &str) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let cache = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_CACHE_ROOT)
            .map_err(|_| host("DOM cache is not installed"))?;
        let proto = self.get_str(Val::from_cell(cache), key)?;
        proto
            .cell
            .ok_or_else(|| host("event prototype is not installed"))
    }

    fn event_construct_base(
        &mut self,
        type_arg: Val<'gc>,
        init: Val<'gc>,
        arg_count: usize,
        construct: bool,
        name: &str,
    ) -> Result<(String, Option<Val<'gc>>, bool, bool, bool), Fail<'gc>> {
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        if !construct {
            return Err(self.type_error(&format!("Constructor {name} requires 'new'")));
        }
        let type_name = self.to_string(type_arg)?;
        let dictionary = self.dom_dictionary(init)?;
        let (bubbles, cancelable, composed) = self.dom_ui_flags(dictionary)?;
        Ok((type_name, dictionary, bubbles, cancelable, composed))
    }

    fn event_alloc_for_ctor(
        &mut self,
        key: &str,
        type_name: &str,
        bubbles: bool,
        cancelable: bool,
        composed: bool,
    ) -> Result<(Gc<'gc, JsCell>, Val<'gc>), Fail<'gc>> {
        let proto = self.event_proto_cell(key)?;
        self.dom_event_alloc_with_proto(type_name, bubbles, cancelable, composed, proto)
    }

    fn event_dictionary_string(
        &mut self,
        dictionary: Option<Val<'gc>>,
        name: &str,
        default: &str,
    ) -> Result<String, Fail<'gc>> {
        let Some(dictionary) = dictionary else {
            return Ok(default.to_owned());
        };
        let value = self.get_str(dictionary, name)?;
        if self.is_undefined(value) {
            return Ok(default.to_owned());
        }
        self.to_string(value)
    }

    fn event_dictionary_bool(
        &mut self,
        dictionary: Option<Val<'gc>>,
        name: &str,
        default: bool,
    ) -> Result<bool, Fail<'gc>> {
        let Some(dictionary) = dictionary else {
            return Ok(default);
        };
        let value = self.get_str(dictionary, name)?;
        if self.is_undefined(value) {
            return Ok(default);
        }
        self.to_boolean(value)
    }

    fn event_dictionary_nullable_element(
        &mut self,
        dictionary: Option<Val<'gc>>,
        name: &str,
        html_only: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(dictionary) = dictionary else {
            return Ok(Val::null());
        };
        let value = self.get_str(dictionary, name)?;
        if self.is_undefined(value) || self.is_null(value) {
            return Ok(Val::null());
        }
        self.require_element_value(value, html_only)?;
        Ok(value)
    }

    fn require_element_value(&mut self, value: Val<'gc>, html_only: bool) -> Result<(), Fail<'gc>> {
        let Some(cell) = value.cell else {
            return Err(self.type_error("The provided value is not an Element"));
        };
        if self.kind(cell)? != KIND_DOM_NODE {
            return Err(self.type_error("The provided value is not an Element"));
        }
        let handle = self.dom_cell_handle(cell)?;
        let node_type = self.dom_host_call(|host| host.node_type(handle))?;
        if node_type != 1 {
            return Err(self.type_error("The provided value is not an Element"));
        }
        if html_only {
            let namespace = self.dom_host_call(|host| host.namespace_uri(handle))?;
            if namespace.as_deref() != Some(HTML_NAMESPACE_URI) {
                return Err(self.type_error("The provided value is not an HTMLElement"));
            }
        }
        Ok(())
    }

    fn event_dictionary_nullable_object(
        &mut self,
        dictionary: Option<Val<'gc>>,
        name: &str,
        type_name: &str,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(dictionary) = dictionary else {
            return Ok(Val::null());
        };
        let value = self.get_str(dictionary, name)?;
        if self.is_undefined(value) || self.is_null(value) {
            return Ok(Val::null());
        }
        if !self.is_object(value)? {
            return Err(
                self.type_error(&format!("The provided value is not of type '{type_name}'"))
            );
        }
        Ok(value)
    }

    fn event_dictionary_storage(
        &mut self,
        dictionary: Option<Val<'gc>>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(dictionary) = dictionary else {
            return Ok(Val::null());
        };
        let value = self.get_str(dictionary, "storageArea")?;
        if self.is_undefined(value) || self.is_null(value) {
            return Ok(Val::null());
        }
        self.require_storage_value(value)?;
        Ok(value)
    }

    fn require_storage_value(&mut self, value: Val<'gc>) -> Result<(), Fail<'gc>> {
        let Some(cell) = value.cell else {
            return Err(self.type_error("The provided value is not of type 'Storage'"));
        };
        if self.kind(cell)? != KIND_WEB_STORAGE {
            return Err(self.type_error("The provided value is not of type 'Storage'"));
        }
        Ok(())
    }

    fn event_dictionary_ports(
        &mut self,
        dictionary: Option<Val<'gc>>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(dictionary) = dictionary else {
            return self.new_array();
        };
        let value = self.get_str(dictionary, "ports")?;
        if self.is_undefined(value) {
            return self.new_array();
        }
        self.message_ports_sequence(value)
    }

    fn message_port_sequence_element(&mut self, value: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(cell) = value.cell else {
            return Err(self.type_error("The provided value is not of type 'MessagePort'"));
        };
        if self.kind(cell)? != KIND_DOM_EVENT_TARGET {
            return Err(self.type_error("The provided value is not of type 'MessagePort'"));
        }
        if self.scope.get(cell).map_err(fail_gc)?.name() != "MessagePort" {
            return Err(self.type_error("The provided value is not of type 'MessagePort'"));
        }
        Ok(value)
    }

    fn message_ports_sequence(&mut self, value: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        if self.is_nullish(value) {
            return Err(self.type_error("The provided value is not a sequence"));
        }
        let iterator = self.get_iterator(value)?;
        let next = self.get_str(iterator, "next")?;
        let array = self.new_array()?;
        let mut index = 0u32;
        loop {
            let step = self.call_value(next, iterator, &[], CallMode::Call)?;
            let (done, element) = self.iterator_result_pair(step)?;
            if done {
                break;
            }
            let element = self.message_port_sequence_element(element)?;
            self.create_data_index(array, index, element)?;
            index = index.saturating_add(1);
        }
        self.set_length(array, f64::from(index))?;
        Ok(array)
    }

    fn event_dictionary_message_source(
        &mut self,
        dictionary: Option<Val<'gc>>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(dictionary) = dictionary else {
            return Ok(Val::null());
        };
        let value = self.get_str(dictionary, "source")?;
        if self.is_undefined(value) || self.is_null(value) {
            return Ok(Val::null());
        }
        self.message_event_source_value(value)
    }

    fn message_event_source_value(&mut self, value: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        if self.same_value(value, Val::from_cell(self.global))? {
            return Ok(value);
        }
        let Some(cell) = value.cell else {
            return Err(self.type_error("The provided value is not of type 'MessageEventSource'"));
        };
        if self.kind(cell)? == KIND_DOM_EVENT_TARGET
            && self.scope.get(cell).map_err(fail_gc)?.name() == "MessagePort"
        {
            return Ok(value);
        }
        Err(self.type_error("The provided value is not of type 'MessageEventSource'"))
    }

    fn event_hidden_get(&mut self, this: Val<'gc>, key: &str) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_ui_load(this, key)
    }

    fn event_hidden_text(&mut self, this: Val<'gc>, key: &str) -> Result<Val<'gc>, Fail<'gc>> {
        let value = self.event_hidden_get(this, key)?;
        if self.is_undefined(value) {
            self.new_string("")
        } else {
            Ok(value)
        }
    }

    fn event_hidden_bool(&mut self, this: Val<'gc>, key: &str) -> Result<Val<'gc>, Fail<'gc>> {
        let value = self.event_hidden_get(this, key)?;
        if self.is_undefined(value) {
            Ok(Val::bool(false))
        } else {
            Ok(Val::bool(self.to_boolean(value)?))
        }
    }

    fn event_hidden_nullable(&mut self, this: Val<'gc>, key: &str) -> Result<Val<'gc>, Fail<'gc>> {
        let value = self.event_hidden_get(this, key)?;
        if self.is_undefined(value) {
            Ok(Val::null())
        } else {
            Ok(value)
        }
    }

    fn event_hidden_nullable_string(
        &mut self,
        this: Val<'gc>,
        key: &str,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.event_hidden_nullable(this, key)
    }

    fn toggle_event_constructor(
        &mut self,
        type_arg: Val<'gc>,
        init: Val<'gc>,
        arg_count: usize,
        new_target: Val<'gc>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let (type_name, dictionary, bubbles, cancelable, composed) =
            self.event_construct_base(type_arg, init, arg_count, construct, "ToggleEvent")?;
        let old_state = self.event_dictionary_string(dictionary, "oldState", "")?;
        let new_state = self.event_dictionary_string(dictionary, "newState", "")?;
        let source = self.event_dictionary_nullable_element(dictionary, "source", false)?;
        let (cell, event) =
            self.event_alloc_for_ctor(KEY_TOGGLE_PROTO, &type_name, bubbles, cancelable, composed)?;
        let old_v = self.new_string(&old_state)?;
        let new_v = self.new_string(&new_state)?;
        self.dom_ui_store(cell, H_OLD_STATE, old_v)?;
        self.dom_ui_store(cell, H_NEW_STATE, new_v)?;
        self.dom_ui_store(cell, H_SOURCE, source)?;
        apply_new_target(self, event, new_target)
    }

    fn submit_event_constructor(
        &mut self,
        type_arg: Val<'gc>,
        init: Val<'gc>,
        arg_count: usize,
        new_target: Val<'gc>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let (type_name, dictionary, bubbles, cancelable, composed) =
            self.event_construct_base(type_arg, init, arg_count, construct, "SubmitEvent")?;
        let submitter = self.event_dictionary_nullable_element(dictionary, "submitter", true)?;
        let (cell, event) =
            self.event_alloc_for_ctor(KEY_SUBMIT_PROTO, &type_name, bubbles, cancelable, composed)?;
        self.dom_ui_store(cell, H_SUBMITTER, submitter)?;
        apply_new_target(self, event, new_target)
    }

    fn formdata_event_constructor(
        &mut self,
        type_arg: Val<'gc>,
        init: Val<'gc>,
        arg_count: usize,
        new_target: Val<'gc>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if arg_count < 2 {
            return Err(self.type_error("2 arguments required, but only 1 present"));
        }
        let (type_name, dictionary, bubbles, cancelable, composed) =
            self.event_construct_base(type_arg, init, arg_count, construct, "FormDataEvent")?;
        let value = match dictionary {
            Some(dictionary) => self.get_str(dictionary, "formData")?,
            None => Val::undef(),
        };
        if self.is_undefined(value) || !self.form_data_is_branded(value)? {
            return Err(self.type_error("The provided value is not of type 'FormData'"));
        }
        let (cell, event) = self.event_alloc_for_ctor(
            KEY_FORMDATA_PROTO,
            &type_name,
            bubbles,
            cancelable,
            composed,
        )?;
        self.dom_ui_store(cell, H_FORMDATA, value)?;
        apply_new_target(self, event, new_target)
    }

    fn command_event_constructor(
        &mut self,
        type_arg: Val<'gc>,
        init: Val<'gc>,
        arg_count: usize,
        new_target: Val<'gc>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let (type_name, dictionary, bubbles, cancelable, composed) =
            self.event_construct_base(type_arg, init, arg_count, construct, "CommandEvent")?;
        let source = self.event_dictionary_nullable_element(dictionary, "source", false)?;
        let command = self.event_dictionary_string(dictionary, "command", "")?;
        let (cell, event) = self.event_alloc_for_ctor(
            KEY_COMMAND_PROTO,
            &type_name,
            bubbles,
            cancelable,
            composed,
        )?;
        let command_v = self.new_string(&command)?;
        self.dom_ui_store(cell, H_SOURCE, source)?;
        self.dom_ui_store(cell, H_COMMAND, command_v)?;
        apply_new_target(self, event, new_target)
    }

    fn page_transition_event_constructor(
        &mut self,
        type_arg: Val<'gc>,
        init: Val<'gc>,
        arg_count: usize,
        new_target: Val<'gc>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let (type_name, dictionary, bubbles, cancelable, composed) =
            self.event_construct_base(type_arg, init, arg_count, construct, "PageTransitionEvent")?;
        let persisted = self.event_dictionary_bool(dictionary, "persisted", false)?;
        let (cell, event) = self.event_alloc_for_ctor(
            KEY_PAGE_TRANSITION_PROTO,
            &type_name,
            bubbles,
            cancelable,
            composed,
        )?;
        self.dom_ui_store(cell, H_PERSISTED, Val::bool(persisted))?;
        apply_new_target(self, event, new_target)
    }

    fn page_reveal_event_constructor(
        &mut self,
        type_arg: Val<'gc>,
        init: Val<'gc>,
        arg_count: usize,
        new_target: Val<'gc>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let (type_name, dictionary, bubbles, cancelable, composed) =
            self.event_construct_base(type_arg, init, arg_count, construct, "PageRevealEvent")?;
        let view_transition =
            self.event_dictionary_nullable_object(dictionary, "viewTransition", "ViewTransition")?;
        let (cell, event) = self.event_alloc_for_ctor(
            KEY_PAGE_REVEAL_PROTO,
            &type_name,
            bubbles,
            cancelable,
            composed,
        )?;
        self.dom_ui_store(cell, H_VIEW_TRANSITION, view_transition)?;
        apply_new_target(self, event, new_target)
    }

    fn page_swap_event_constructor(
        &mut self,
        type_arg: Val<'gc>,
        init: Val<'gc>,
        arg_count: usize,
        new_target: Val<'gc>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let (type_name, dictionary, bubbles, cancelable, composed) =
            self.event_construct_base(type_arg, init, arg_count, construct, "PageSwapEvent")?;
        let activation = self.event_dictionary_nullable_object(
            dictionary,
            "activation",
            "NavigationActivation",
        )?;
        let view_transition =
            self.event_dictionary_nullable_object(dictionary, "viewTransition", "ViewTransition")?;
        let (cell, event) = self.event_alloc_for_ctor(
            KEY_PAGE_SWAP_PROTO,
            &type_name,
            bubbles,
            cancelable,
            composed,
        )?;
        self.dom_ui_store(cell, H_ACTIVATION, activation)?;
        self.dom_ui_store(cell, H_VIEW_TRANSITION, view_transition)?;
        apply_new_target(self, event, new_target)
    }

    fn track_event_constructor(
        &mut self,
        type_arg: Val<'gc>,
        init: Val<'gc>,
        arg_count: usize,
        new_target: Val<'gc>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let (type_name, dictionary, bubbles, cancelable, composed) =
            self.event_construct_base(type_arg, init, arg_count, construct, "TrackEvent")?;
        let track = self.event_dictionary_nullable_object(dictionary, "track", "MediaTrack")?;
        let (cell, event) =
            self.event_alloc_for_ctor(KEY_TRACK_PROTO, &type_name, bubbles, cancelable, composed)?;
        self.dom_ui_store(cell, H_TRACK, track)?;
        apply_new_target(self, event, new_target)
    }

    fn storage_event_constructor(
        &mut self,
        type_arg: Val<'gc>,
        init: Val<'gc>,
        arg_count: usize,
        new_target: Val<'gc>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let (type_name, dictionary, bubbles, cancelable, composed) =
            self.event_construct_base(type_arg, init, arg_count, construct, "StorageEvent")?;
        let key = self.event_dictionary_nullable_string_value(dictionary, "key")?;
        let old_value = self.event_dictionary_nullable_string_value(dictionary, "oldValue")?;
        let new_value = self.event_dictionary_nullable_string_value(dictionary, "newValue")?;
        let url = self.event_dictionary_string(dictionary, "url", "")?;
        let storage = self.event_dictionary_storage(dictionary)?;
        let proto = self.event_proto_cell(KEY_STORAGE_PROTO)?;
        let (cell, event) =
            self.dom_event_alloc_with_proto(&type_name, bubbles, cancelable, composed, proto)?;
        let url_v = self.new_string(&url)?;
        self.dom_ui_store(cell, H_KEY, key)?;
        self.dom_ui_store(cell, H_OLD_VALUE, old_value)?;
        self.dom_ui_store(cell, H_NEW_VALUE, new_value)?;
        self.dom_ui_store(cell, H_URL, url_v)?;
        self.dom_ui_store(cell, H_STORAGE_AREA, storage)?;
        apply_new_target(self, event, new_target)
    }

    fn event_dictionary_nullable_string_value(
        &mut self,
        dictionary: Option<Val<'gc>>,
        name: &str,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(dictionary) = dictionary else {
            return Ok(Val::null());
        };
        let value = self.get_str(dictionary, name)?;
        if self.is_undefined(value) || self.is_null(value) {
            return Ok(Val::null());
        }
        let text = self.to_string(value)?;
        self.new_string(&text)
    }

    fn storage_event_init(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if args.is_empty() {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        let cell = self.dom_event_cell(this)?;
        let type_name = self.to_string(args[0])?;
        let bubbles = self.optional_bool_arg(args, 1, false)?;
        let cancelable = self.optional_bool_arg(args, 2, false)?;
        let key = self.optional_nullable_string_arg(args, 3)?;
        let old_value = self.optional_nullable_string_arg(args, 4)?;
        let new_value = self.optional_nullable_string_arg(args, 5)?;
        let url = self.optional_string_arg(args, 6, "")?;
        let storage_area = match self.optional_value_arg(args, 7) {
            Some(value) if !self.is_null(value) => {
                self.require_storage_value(value)?;
                value
            }
            _ => Val::null(),
        };
        if self.dom_event_flag(cell, FLAG_DISPATCHING)? {
            return Ok(Val::undef());
        }
        self.dom_event_initialize(cell, &type_name, bubbles, cancelable)?;
        let url_v = self.new_string(&url)?;
        self.dom_ui_store(cell, H_KEY, key)?;
        self.dom_ui_store(cell, H_OLD_VALUE, old_value)?;
        self.dom_ui_store(cell, H_NEW_VALUE, new_value)?;
        self.dom_ui_store(cell, H_URL, url_v)?;
        self.dom_ui_store(cell, H_STORAGE_AREA, storage_area)?;
        Ok(Val::undef())
    }

    pub(crate) fn message_event_constructor(
        &mut self,
        type_arg: Val<'gc>,
        init: Val<'gc>,
        arg_count: usize,
        new_target: Val<'gc>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let (type_name, dictionary, bubbles, cancelable, composed) =
            self.event_construct_base(type_arg, init, arg_count, construct, "MessageEvent")?;
        let data = match dictionary {
            Some(dictionary) => {
                let value = self.get_str(dictionary, "data")?;
                if self.is_undefined(value) {
                    Val::null()
                } else {
                    value
                }
            }
            None => Val::null(),
        };
        let origin = self.event_dictionary_string(dictionary, "origin", "")?;
        let last_event_id = self.event_dictionary_string(dictionary, "lastEventId", "")?;
        let source = self.event_dictionary_message_source(dictionary)?;
        let ports = self.event_dictionary_ports(dictionary)?;
        let proto = self.event_proto_cell(KEY_MESSAGE_PROTO)?;
        let (cell, event) =
            self.dom_event_alloc_with_proto(&type_name, bubbles, cancelable, composed, proto)?;
        let origin_v = self.new_string(&origin)?;
        let last_v = self.new_string(&last_event_id)?;
        self.dom_event_set_detail(cell, data)?;
        self.dom_ui_store(cell, H_ORIGIN, origin_v)?;
        self.dom_ui_store(cell, H_LAST_EVENT_ID, last_v)?;
        self.dom_ui_store(cell, H_SOURCE, source)?;
        self.dom_ui_store(cell, H_PORTS, ports)?;
        apply_new_target(self, event, new_target)
    }

    fn message_event_init(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if args.is_empty() {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        let cell = self.dom_event_cell(this)?;
        let type_name = self.to_string(args[0])?;
        let bubbles = self.optional_bool_arg(args, 1, false)?;
        let cancelable = self.optional_bool_arg(args, 2, false)?;
        let data = self.optional_value_arg(args, 3).unwrap_or(Val::null());
        let origin = self.optional_string_arg(args, 4, "")?;
        let last_event_id = self.optional_string_arg(args, 5, "")?;
        let source = match self.optional_value_arg(args, 6) {
            Some(value) if !self.is_null(value) => self.message_event_source_value(value)?,
            _ => Val::null(),
        };
        let ports = match self.optional_value_arg(args, 7) {
            Some(value) => self.message_ports_sequence(value)?,
            None => self.new_array()?,
        };
        if self.dom_event_flag(cell, FLAG_DISPATCHING)? {
            return Ok(Val::undef());
        }
        self.dom_event_initialize(cell, &type_name, bubbles, cancelable)?;
        self.dom_event_set_detail(cell, data)?;
        let origin_v = self.new_string(&origin)?;
        let last_v = self.new_string(&last_event_id)?;
        self.dom_ui_store(cell, H_ORIGIN, origin_v)?;
        self.dom_ui_store(cell, H_LAST_EVENT_ID, last_v)?;
        self.dom_ui_store(cell, H_SOURCE, source)?;
        self.dom_ui_store(cell, H_PORTS, ports)?;
        Ok(Val::undef())
    }

    fn message_event_ports(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let value = self.event_hidden_get(this, H_PORTS)?;
        if self.is_undefined(value) {
            let ports = self.new_array()?;
            if let Some(cell) = this.cell {
                self.dom_ui_store(cell, H_PORTS, ports)?;
            }
            return Ok(ports);
        }
        Ok(value)
    }

    fn optional_value_arg(&mut self, args: &[Val<'gc>], index: usize) -> Option<Val<'gc>> {
        let value = args.get(index).copied()?;
        if self.is_undefined(value) {
            None
        } else {
            Some(value)
        }
    }

    fn optional_bool_arg(
        &mut self,
        args: &[Val<'gc>],
        index: usize,
        default: bool,
    ) -> Result<bool, Fail<'gc>> {
        match self.optional_value_arg(args, index) {
            Some(value) => self.to_boolean(value),
            None => Ok(default),
        }
    }

    fn optional_string_arg(
        &mut self,
        args: &[Val<'gc>],
        index: usize,
        default: &str,
    ) -> Result<String, Fail<'gc>> {
        match self.optional_value_arg(args, index) {
            Some(value) => self.to_string(value),
            None => Ok(default.to_owned()),
        }
    }

    fn optional_nullable_string_arg(
        &mut self,
        args: &[Val<'gc>],
        index: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        match self.optional_value_arg(args, index) {
            Some(value) if !self.is_null(value) => {
                let text = self.to_string(value)?;
                self.new_string(&text)
            }
            _ => Ok(Val::null()),
        }
    }
}
