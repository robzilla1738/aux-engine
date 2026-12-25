//! WHATWG `XMLHttpRequest`, `XMLHttpRequestEventTarget`, `XMLHttpRequestUpload`, and `ProgressEvent`.
//!
//! Spec: WHATWG XMLHttpRequest Standard §§3–6 (`XMLHttpRequestEventTarget`,
//! `XMLHttpRequestUpload`, `XMLHttpRequest`, `ProgressEvent`) layered over the
//! shared WHATWG Fetch network core in [`super::fetch_api`].

use ae_encoding::{decode_with_bom_sniffing, encoding_for_label, utf8_decode};
use ae_gc::{Gc, GcError, GcScope};
use ae_url::Url as ParsedUrl;

use super::dom_event::{
    FLAG_BUBBLES, FLAG_CANCELABLE, FLAG_COMPOSED, FLAG_INITIALIZED, FLAG_TRUSTED,
};
use super::exec_run::fail_gc;
use super::fetch_api::{
    FetchNetworkOutcome, FetchNetworkParams, HeaderList, is_forbidden_method,
    is_forbidden_request_header, is_valid_header_name, normalize_header_value,
    normalize_method_casing, parse_simple_mime_essence,
};
use super::streams_blob::normalize_blob_mime;
use super::{Fail, Interp, PKey, Val, host};
use crate::cell::{
    JsCell, KIND_DOM_EVENT, KIND_DOM_EVENT_TARGET, KIND_DOM_NODE, KIND_ORDINARY, Key,
};
use crate::native::{
    DOM_EVENT_PROTO_ROOT, SYM_TO_STRING_TAG, apply_new_target, def_accessor_pair, def_gc,
    def_gc_key, def_num, make_fn, parse_json_value,
};

pub(crate) const N_XHR_BASE: u32 = 31_000;

const N_PROGRESS_EVENT_CTOR: u32 = N_XHR_BASE;
const N_PROGRESS_EVENT_LENGTH_COMPUTABLE: u32 = N_XHR_BASE + 1;
const N_PROGRESS_EVENT_LOADED: u32 = N_XHR_BASE + 2;
const N_PROGRESS_EVENT_TOTAL: u32 = N_XHR_BASE + 3;

const N_XHR_ET_CTOR: u32 = N_XHR_BASE + 4;
const N_XHR_UPLOAD_CTOR: u32 = N_XHR_BASE + 5;
const N_XHR_CTOR: u32 = N_XHR_BASE + 6;

const N_XHR_ONREADYSTATECHANGE_GET: u32 = N_XHR_BASE + 7;
const N_XHR_ONREADYSTATECHANGE_SET: u32 = N_XHR_BASE + 8;
const N_XHR_READY_STATE: u32 = N_XHR_BASE + 9;
const N_XHR_OPEN: u32 = N_XHR_BASE + 10;
const N_XHR_SET_REQUEST_HEADER: u32 = N_XHR_BASE + 11;
const N_XHR_TIMEOUT_GET: u32 = N_XHR_BASE + 12;
const N_XHR_TIMEOUT_SET: u32 = N_XHR_BASE + 13;
const N_XHR_WITH_CREDENTIALS_GET: u32 = N_XHR_BASE + 14;
const N_XHR_WITH_CREDENTIALS_SET: u32 = N_XHR_BASE + 15;
const N_XHR_UPLOAD: u32 = N_XHR_BASE + 16;
const N_XHR_SEND: u32 = N_XHR_BASE + 17;
const N_XHR_ABORT: u32 = N_XHR_BASE + 18;
const N_XHR_RESPONSE_URL: u32 = N_XHR_BASE + 19;
const N_XHR_STATUS: u32 = N_XHR_BASE + 20;
const N_XHR_STATUS_TEXT: u32 = N_XHR_BASE + 21;
const N_XHR_GET_RESPONSE_HEADER: u32 = N_XHR_BASE + 22;
const N_XHR_GET_ALL_RESPONSE_HEADERS: u32 = N_XHR_BASE + 23;
const N_XHR_OVERRIDE_MIME_TYPE: u32 = N_XHR_BASE + 24;
const N_XHR_RESPONSE_TYPE_GET: u32 = N_XHR_BASE + 25;
const N_XHR_RESPONSE_TYPE_SET: u32 = N_XHR_BASE + 26;
const N_XHR_RESPONSE: u32 = N_XHR_BASE + 27;
const N_XHR_RESPONSE_TEXT: u32 = N_XHR_BASE + 28;
const N_XHR_RESPONSE_XML: u32 = N_XHR_BASE + 29;
const N_XHR_TASK_RUN: u32 = N_XHR_BASE + 30;

const XHR_EVENT_HANDLERS: &[&str] = &[
    "onloadstart",
    "onprogress",
    "onabort",
    "onerror",
    "onload",
    "ontimeout",
    "onloadend",
];
const N_XHR_ET_HANDLER_GET_BASE: u32 = N_XHR_BASE + 32;
const N_XHR_ET_HANDLER_SET_BASE: u32 = N_XHR_ET_HANDLER_GET_BASE + XHR_EVENT_HANDLERS.len() as u32;
const N_XHR_END: u32 = N_XHR_ET_HANDLER_SET_BASE + XHR_EVENT_HANDLERS.len() as u32;

const UNSENT: u16 = 0;
const OPENED: u16 = 1;
const HEADERS_RECEIVED: u16 = 2;
const LOADING: u16 = 3;
const DONE: u16 = 4;

const KEY_PROGRESS_EVENT_PROTO: &str = "xhr.progressEvent.proto";
const KEY_XHR_UPLOAD_PROTO: &str = "xhr.upload.proto";
const KEY_XHR_PROTO: &str = "xhr.proto";
const KEY_XHR_TASK_FN: &str = "xhr.task";

const BRAND_XHR: &str = "XMLHttpRequest";
const BRAND_XHR_UPLOAD: &str = "XMLHttpRequestUpload";

/// Whether `id` belongs to `xhr`.
pub(crate) fn owns(id: u32) -> bool {
    (N_XHR_BASE..N_XHR_END).contains(&id)
}

/// Dispatches `XMLHttpRequest` and `ProgressEvent` natives.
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
        N_PROGRESS_EVENT_CTOR => {
            vm.progress_event_construct(arg(0), arg(1), args.len(), new_target, construct)
        }
        N_PROGRESS_EVENT_LENGTH_COMPUTABLE => vm.progress_event_prop(this, "\0lengthComputable"),
        N_PROGRESS_EVENT_LOADED => vm.progress_event_prop(this, "\0loaded"),
        N_PROGRESS_EVENT_TOTAL => vm.progress_event_prop(this, "\0total"),

        N_XHR_ET_CTOR | N_XHR_UPLOAD_CTOR => Err(vm.type_error("Illegal constructor")),
        N_XHR_CTOR => vm.xhr_constructor(new_target, construct),

        N_XHR_ONREADYSTATECHANGE_GET => vm.xhr_idl_handler_get(this, "readystatechange", false),
        N_XHR_ONREADYSTATECHANGE_SET => {
            vm.xhr_idl_handler_set(this, "readystatechange", arg(0), false)
        }
        N_XHR_READY_STATE => vm.xhr_ready_state(this),
        N_XHR_OPEN => vm.xhr_open(this, arg(0), arg(1), arg(2), arg(3), arg(4), args.len()),
        N_XHR_SET_REQUEST_HEADER => vm.xhr_set_request_header(this, arg(0), arg(1), args.len()),
        N_XHR_TIMEOUT_GET => vm.xhr_timeout_get(this),
        N_XHR_TIMEOUT_SET => vm.xhr_timeout_set(this, arg(0)),
        N_XHR_WITH_CREDENTIALS_GET => vm.xhr_with_credentials_get(this),
        N_XHR_WITH_CREDENTIALS_SET => vm.xhr_with_credentials_set(this, arg(0)),
        N_XHR_UPLOAD => vm.xhr_upload_get(this),
        N_XHR_SEND => vm.xhr_send(this, arg(0), args.len()),
        N_XHR_ABORT => vm.xhr_abort(this),
        N_XHR_RESPONSE_URL => vm.xhr_response_url(this),
        N_XHR_STATUS => vm.xhr_status(this),
        N_XHR_STATUS_TEXT => vm.xhr_status_text(this),
        N_XHR_GET_RESPONSE_HEADER => vm.xhr_get_response_header(this, arg(0), args.len()),
        N_XHR_GET_ALL_RESPONSE_HEADERS => vm.xhr_get_all_response_headers(this),
        N_XHR_OVERRIDE_MIME_TYPE => vm.xhr_override_mime_type(this, arg(0), args.len()),
        N_XHR_RESPONSE_TYPE_GET => vm.xhr_response_type_get(this),
        N_XHR_RESPONSE_TYPE_SET => vm.xhr_response_type_set(this, arg(0)),
        N_XHR_RESPONSE => vm.xhr_response_get(this),
        N_XHR_RESPONSE_TEXT => vm.xhr_response_text_get(this),
        N_XHR_RESPONSE_XML => vm.xhr_response_xml_get(this),
        N_XHR_TASK_RUN => vm.xhr_task_run(arg(0), arg(1)),
        _ => {
            if let Some(idx) = id.checked_sub(N_XHR_ET_HANDLER_GET_BASE)
                && let Some(attr) = XHR_EVENT_HANDLERS.get(idx as usize)
            {
                return vm.xhr_idl_handler_get(this, &attr[2..], true);
            }
            if let Some(idx) = id.checked_sub(N_XHR_ET_HANDLER_SET_BASE)
                && let Some(attr) = XHR_EVENT_HANDLERS.get(idx as usize)
            {
                return vm.xhr_idl_handler_set(this, &attr[2..], arg(0), true);
            }
            Err(host(format!("unknown xhr native {id}")))
        }
    }
}

fn alloc_tagged_proto<'gc>(
    scope: &mut GcScope<'gc>,
    parent_proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    name: &str,
) -> Result<Gc<'gc, JsCell>, GcError> {
    let proto = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_ORDINARY);
        cell.set_proto(token.field(parent_proto));
        cell
    })?;
    let tag = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(crate::cell::KIND_STRING);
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
    )?;
    Ok(proto)
}

fn install_iface<'gc>(
    scope: &mut GcScope<'gc>,
    global: Gc<'gc, JsCell>,
    name: &str,
    length: u32,
    native_id: u32,
    proto: Gc<'gc, JsCell>,
    parent_ctor: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
    constructible: bool,
) -> Result<Gc<'gc, JsCell>, GcError> {
    let ctor = make_fn(
        scope,
        name,
        length,
        native_id,
        function_proto,
        constructible,
    )?;
    scope.write_field(ctor, |cell| cell.proto(), Some(parent_ctor))?;
    def_gc(scope, ctor, "prototype", proto, false, false, false)?;
    def_gc(scope, proto, "constructor", ctor, true, false, true)?;
    def_gc(scope, global, name, ctor, true, false, true)?;
    Ok(ctor)
}

/// Installs `ProgressEvent`, `XMLHttpRequestEventTarget`, `XMLHttpRequestUpload`, and `XMLHttpRequest`.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub(crate) fn install<'gc>(
    scope: &mut GcScope<'gc>,
    global: Gc<'gc, JsCell>,
    cache: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
    event_target_proto: Gc<'gc, JsCell>,
    event_target_ctor: Gc<'gc, JsCell>,
    event_proto: Gc<'gc, JsCell>,
    event_ctor: Gc<'gc, JsCell>,
) -> Result<(), GcError> {
    // 1. ProgressEvent (WHATWG XHR §6)
    let progress_proto = alloc_tagged_proto(scope, event_proto, string_proto, "ProgressEvent")?;
    for (name, id) in [
        ("lengthComputable", N_PROGRESS_EVENT_LENGTH_COMPUTABLE),
        ("loaded", N_PROGRESS_EVENT_LOADED),
        ("total", N_PROGRESS_EVENT_TOTAL),
    ] {
        let getter = make_fn(scope, &format!("get {name}"), 0, id, function_proto, false)?;
        def_accessor_pair(scope, progress_proto, name, Some(getter), None)?;
    }
    let _progress_ctor = install_iface(
        scope,
        global,
        "ProgressEvent",
        1,
        N_PROGRESS_EVENT_CTOR,
        progress_proto,
        event_ctor,
        function_proto,
        true,
    )?;
    def_gc(
        scope,
        cache,
        KEY_PROGRESS_EVENT_PROTO,
        progress_proto,
        false,
        false,
        false,
    )?;

    // 2. XMLHttpRequestEventTarget (WHATWG XHR §3.1)
    let xhr_et_proto = alloc_tagged_proto(
        scope,
        event_target_proto,
        string_proto,
        "XMLHttpRequestEventTarget",
    )?;
    for (idx, attr) in XHR_EVENT_HANDLERS.iter().enumerate() {
        let get_fn = make_fn(
            scope,
            &format!("get {attr}"),
            0,
            N_XHR_ET_HANDLER_GET_BASE + idx as u32,
            function_proto,
            false,
        )?;
        let set_fn = make_fn(
            scope,
            &format!("set {attr}"),
            1,
            N_XHR_ET_HANDLER_SET_BASE + idx as u32,
            function_proto,
            false,
        )?;
        def_accessor_pair(scope, xhr_et_proto, attr, Some(get_fn), Some(set_fn))?;
    }
    let xhr_et_ctor = install_iface(
        scope,
        global,
        "XMLHttpRequestEventTarget",
        0,
        N_XHR_ET_CTOR,
        xhr_et_proto,
        event_target_ctor,
        function_proto,
        false,
    )?;

    // 3. XMLHttpRequestUpload (WHATWG XHR §3.1)
    let upload_proto = alloc_tagged_proto(scope, xhr_et_proto, string_proto, BRAND_XHR_UPLOAD)?;
    let _upload_ctor = install_iface(
        scope,
        global,
        BRAND_XHR_UPLOAD,
        0,
        N_XHR_UPLOAD_CTOR,
        upload_proto,
        xhr_et_ctor,
        function_proto,
        false,
    )?;
    def_gc(
        scope,
        cache,
        KEY_XHR_UPLOAD_PROTO,
        upload_proto,
        false,
        false,
        false,
    )?;

    // 4. XMLHttpRequest (WHATWG XHR §4)
    let xhr_proto = alloc_tagged_proto(scope, xhr_et_proto, string_proto, BRAND_XHR)?;
    for (name, get_id, set_id) in [
        (
            "onreadystatechange",
            N_XHR_ONREADYSTATECHANGE_GET,
            Some(N_XHR_ONREADYSTATECHANGE_SET),
        ),
        ("readyState", N_XHR_READY_STATE, None),
        ("timeout", N_XHR_TIMEOUT_GET, Some(N_XHR_TIMEOUT_SET)),
        (
            "withCredentials",
            N_XHR_WITH_CREDENTIALS_GET,
            Some(N_XHR_WITH_CREDENTIALS_SET),
        ),
        ("upload", N_XHR_UPLOAD, None),
        ("responseURL", N_XHR_RESPONSE_URL, None),
        ("status", N_XHR_STATUS, None),
        ("statusText", N_XHR_STATUS_TEXT, None),
        (
            "responseType",
            N_XHR_RESPONSE_TYPE_GET,
            Some(N_XHR_RESPONSE_TYPE_SET),
        ),
        ("response", N_XHR_RESPONSE, None),
        ("responseText", N_XHR_RESPONSE_TEXT, None),
        ("responseXML", N_XHR_RESPONSE_XML, None),
    ] {
        let get_fn = make_fn(
            scope,
            &format!("get {name}"),
            0,
            get_id,
            function_proto,
            false,
        )?;
        let set_fn = match set_id {
            Some(sid) => Some(make_fn(
                scope,
                &format!("set {name}"),
                1,
                sid,
                function_proto,
                false,
            )?),
            None => None,
        };
        def_accessor_pair(scope, xhr_proto, name, Some(get_fn), set_fn)?;
    }
    for (name, len, id) in [
        ("open", 2, N_XHR_OPEN),
        ("setRequestHeader", 2, N_XHR_SET_REQUEST_HEADER),
        ("send", 0, N_XHR_SEND),
        ("abort", 0, N_XHR_ABORT),
        ("getResponseHeader", 1, N_XHR_GET_RESPONSE_HEADER),
        ("getAllResponseHeaders", 0, N_XHR_GET_ALL_RESPONSE_HEADERS),
        ("overrideMimeType", 1, N_XHR_OVERRIDE_MIME_TYPE),
    ] {
        let f = make_fn(scope, name, len, id, function_proto, false)?;
        def_gc(scope, xhr_proto, name, f, true, true, true)?;
    }
    let xhr_ctor = install_iface(
        scope,
        global,
        BRAND_XHR,
        0,
        N_XHR_CTOR,
        xhr_proto,
        xhr_et_ctor,
        function_proto,
        true,
    )?;
    for (name, val) in [
        ("UNSENT", UNSENT),
        ("OPENED", OPENED),
        ("HEADERS_RECEIVED", HEADERS_RECEIVED),
        ("LOADING", LOADING),
        ("DONE", DONE),
    ] {
        let bits = crate::value::float_bits(f64::from(val));
        def_num(scope, xhr_ctor, name, bits, false, true, false)?;
        def_num(scope, xhr_proto, name, bits, false, true, false)?;
    }
    def_gc(scope, cache, KEY_XHR_PROTO, xhr_proto, false, false, false)?;

    let task_fn = make_fn(scope, "xhrTask", 2, N_XHR_TASK_RUN, function_proto, false)?;
    def_gc(scope, cache, KEY_XHR_TASK_FN, task_fn, false, false, false)?;
    Ok(())
}

impl<'gc> Interp<'gc> {
    fn progress_event_construct(
        &mut self,
        type_arg: Val<'gc>,
        init: Val<'gc>,
        arg_count: usize,
        new_target: Val<'gc>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !construct {
            return Err(self.type_error("Constructor ProgressEvent requires 'new'"));
        }
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        let type_name = self.to_string(type_arg)?;
        let mut flags = FLAG_INITIALIZED;
        let mut length_computable = false;
        let mut loaded = 0.0_f64;
        let mut total = 0.0_f64;
        if arg_count >= 2 && !self.is_nullish(init) {
            if !self.is_object(init)? {
                return Err(self.type_error("The event init argument is not an object"));
            }
            if self.bool_prop(init, "bubbles")? {
                flags |= FLAG_BUBBLES;
            }
            if self.bool_prop(init, "cancelable")? {
                flags |= FLAG_CANCELABLE;
            }
            if self.bool_prop(init, "composed")? {
                flags |= FLAG_COMPOSED;
            }
            length_computable = self.bool_prop(init, "lengthComputable")?;
            let lv = self.get_str(init, "loaded")?;
            if !self.is_undefined(lv) {
                loaded = to_uint64_clamp(self.to_number(lv)?);
            }
            let tv = self.get_str(init, "total")?;
            if !self.is_undefined(tv) {
                total = to_uint64_clamp(self.to_number(tv)?);
            }
        }
        let event =
            self.alloc_progress_event(&type_name, flags, length_computable, loaded, total)?;
        apply_new_target(self, event, new_target)
    }

    fn alloc_progress_event(
        &mut self,
        type_name: &str,
        flags: u32,
        length_computable: bool,
        loaded: f64,
        total: f64,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cache = self.dom_cache_value()?;
        let proto = self
            .get_str(cache, KEY_PROGRESS_EVENT_PROTO)?
            .cell
            .map_or_else(
                || {
                    self.scope
                        .handle_from_named_root::<JsCell>(DOM_EVENT_PROTO_ROOT)
                        .map_err(fail_gc)
                },
                Ok,
            )?;
        let time_stamp = self.dom_event_next_time_stamp()?;
        let cell = self.alloc_with(|token| {
            let mut c = JsCell::blank(KIND_DOM_EVENT);
            c.set_proto(token.field(proto));
            c.set_primitive_id(flags);
            c.assign_text(type_name);
            c.set_number(time_stamp);
            c
        })?;
        let val = Val::from_cell(cell);
        self.dom_event_attach_own_is_trusted(val)?;
        self.def_val(
            cell,
            &PKey::Str("\0lengthComputable".into()),
            Val::bool(length_computable),
            false,
            false,
            true,
        )?;
        self.def_val(
            cell,
            &PKey::Str("\0loaded".into()),
            Val::number(loaded),
            false,
            false,
            true,
        )?;
        self.def_val(
            cell,
            &PKey::Str("\0total".into()),
            Val::number(total),
            false,
            false,
            true,
        )?;
        Ok(val)
    }

    fn progress_event_prop(&mut self, this: Val<'gc>, slot: &str) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.kind(cell)? != KIND_DOM_EVENT {
            return Err(self.type_error("Illegal invocation"));
        }
        let val = self.get_str(this, slot)?;
        if self.is_undefined(val) {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(val)
    }

    fn xhr_constructor(
        &mut self,
        new_target: Val<'gc>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !construct {
            return Err(self.type_error("Constructor XMLHttpRequest requires 'new'"));
        }
        let cache = self.dom_cache_value()?;
        let xhr_proto = self
            .get_str(cache, KEY_XHR_PROTO)?
            .cell
            .ok_or_else(|| host("XMLHttpRequest lost its prototype"))?;
        let upload_proto = self
            .get_str(cache, KEY_XHR_UPLOAD_PROTO)?
            .cell
            .ok_or_else(|| host("XMLHttpRequestUpload lost its prototype"))?;

        let xhr_key = self.dom_event_target_allocate_key()?;
        let xhr_cell = self.alloc_with(|token| {
            let mut obj = JsCell::blank(KIND_DOM_EVENT_TARGET);
            obj.set_proto(token.field(xhr_proto));
            obj.assign_name(BRAND_XHR);
            obj.assign_text(&xhr_key);
            obj
        })?;
        let xhr = apply_new_target(self, Val::from_cell(xhr_cell), new_target)?;
        self.set_str(cache, &xhr_key, xhr, true)?;

        let upload_key = self.dom_event_target_allocate_key()?;
        let upload_cell = self.alloc_with(|token| {
            let mut obj = JsCell::blank(KIND_DOM_EVENT_TARGET);
            obj.set_proto(token.field(upload_proto));
            obj.assign_name(BRAND_XHR_UPLOAD);
            obj.assign_text(&upload_key);
            obj
        })?;
        let upload = Val::from_cell(upload_cell);
        self.set_str(cache, &upload_key, upload, true)?;

        self.init_xhr_state(&xhr_key, upload)?;
        Ok(xhr)
    }

    fn init_xhr_state(&mut self, key: &str, upload: Val<'gc>) -> Result<(), Fail<'gc>> {
        let state = self.new_object()?;
        let req_headers = self.new_array()?;
        let resp_headers = self.new_array()?;
        let empty = self.new_string("")?;
        self.set_str(state, "readyState", Val::number(f64::from(UNSENT)), true)?;
        self.set_str(state, "gen", Val::number(0.0), true)?;
        self.set_str(state, "sendFlag", Val::bool(false), true)?;
        self.set_str(state, "aborted", Val::bool(false), true)?;
        self.set_str(state, "synchronous", Val::bool(false), true)?;
        self.set_str(state, "networkError", Val::bool(false), true)?;
        self.set_str(state, "timeout", Val::number(0.0), true)?;
        self.set_str(state, "withCredentials", Val::bool(false), true)?;
        self.set_str(state, "upload", upload, true)?;
        self.set_str(state, "method", empty, true)?;
        self.set_str(state, "url", empty, true)?;
        self.set_str(state, "reqHeaders", req_headers, true)?;
        self.set_str(state, "overrideMime", Val::null(), true)?;
        self.set_str(state, "responseType", empty, true)?;
        self.set_str(state, "responseURL", empty, true)?;
        self.set_str(state, "status", Val::number(0.0), true)?;
        self.set_str(state, "statusText", empty, true)?;
        self.set_str(state, "respHeaders", resp_headers, true)?;
        self.set_str(state, "respBytes", Val::undef(), true)?;
        self.set_str(state, "cachedResponse", Val::undef(), true)?;
        let cache = self.dom_cache_value()?;
        self.set_str(cache, &format!("xhr.{key}"), state, true)?;
        Ok(())
    }

    fn require_xhr_key(&mut self, this: Val<'gc>) -> Result<String, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.kind(cell)? != KIND_DOM_EVENT_TARGET {
            return Err(self.type_error("Illegal invocation"));
        }
        let obj = self.scope.get(cell).map_err(fail_gc)?;
        if obj.name() != BRAND_XHR {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(obj.text().to_owned())
    }

    fn require_xhr_et_key(
        &mut self,
        this: Val<'gc>,
        allow_upload: bool,
    ) -> Result<String, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.kind(cell)? != KIND_DOM_EVENT_TARGET {
            return Err(self.type_error("Illegal invocation"));
        }
        let obj = self.scope.get(cell).map_err(fail_gc)?;
        let valid = obj.name() == BRAND_XHR || (allow_upload && obj.name() == BRAND_XHR_UPLOAD);
        if !valid {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(obj.text().to_owned())
    }

    fn xhr_state(&mut self, key: &str) -> Result<Val<'gc>, Fail<'gc>> {
        let cache = self.dom_cache_value()?;
        let state = self.get_str(cache, &format!("xhr.{key}"))?;
        if self.is_undefined(state) {
            return Err(host("missing XMLHttpRequest state"));
        }
        Ok(state)
    }

    fn xhr_idl_handler_get(
        &mut self,
        this: Val<'gc>,
        event_type: &str,
        allow_upload: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let key = self.require_xhr_et_key(this, allow_upload)?;
        Ok(self
            .dom_find_active_idl_handler(&key, event_type)?
            .map_or_else(Val::null, |record| {
                self.get_str(record, "2").unwrap_or_else(|_| Val::null())
            }))
    }

    fn xhr_idl_handler_set(
        &mut self,
        this: Val<'gc>,
        event_type: &str,
        value: Val<'gc>,
        allow_upload: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let key = self.require_xhr_et_key(this, allow_upload)?;
        if self.is_callable(value)? {
            self.dom_activate_or_update_idl_handler(&key, event_type, value)?;
        } else {
            self.dom_deactivate_idl_handler(&key, event_type)?;
        }
        Ok(Val::undef())
    }

    fn xhr_ready_state(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let key = self.require_xhr_key(this)?;
        let state = self.xhr_state(&key)?;
        self.get_str(state, "readyState")
    }

    fn xhr_upload_get(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let key = self.require_xhr_key(this)?;
        let state = self.xhr_state(&key)?;
        self.get_str(state, "upload")
    }

    fn xhr_timeout_get(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let key = self.require_xhr_key(this)?;
        let state = self.xhr_state(&key)?;
        self.get_str(state, "timeout")
    }

    fn xhr_timeout_set(&mut self, this: Val<'gc>, val: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let key = self.require_xhr_key(this)?;
        let state = self.xhr_state(&key)?;
        let n = f64::from(crate::value::to_uint32(self.to_number(val)?));
        if self.bool_prop(state, "synchronous")? {
            return Err(self.dom_exception(
                "InvalidAccessError",
                "Cannot set timeout on synchronous XMLHttpRequest",
            ));
        }
        self.set_str(state, "timeout", Val::number(n), true)?;
        Ok(Val::undef())
    }

    fn xhr_with_credentials_get(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let key = self.require_xhr_key(this)?;
        let state = self.xhr_state(&key)?;
        self.get_str(state, "withCredentials")
    }

    fn xhr_with_credentials_set(
        &mut self,
        this: Val<'gc>,
        val: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let key = self.require_xhr_key(this)?;
        let state = self.xhr_state(&key)?;
        let b = self.to_boolean(val)?;
        let rs = self.u16_prop(state, "readyState")?;
        let sending = self.bool_prop(state, "sendFlag")?;
        if (rs != UNSENT && rs != OPENED) || sending {
            return Err(self.dom_exception(
                "InvalidStateError",
                "Cannot set withCredentials in current XMLHttpRequest state",
            ));
        }
        self.set_str(state, "withCredentials", Val::bool(b), true)?;
        Ok(Val::undef())
    }

    fn xhr_response_type_get(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let key = self.require_xhr_key(this)?;
        let state = self.xhr_state(&key)?;
        self.get_str(state, "responseType")
    }

    fn xhr_response_type_set(
        &mut self,
        this: Val<'gc>,
        val: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let key = self.require_xhr_key(this)?;
        let s = self.to_string(val)?;
        let valid = matches!(
            s.as_str(),
            "" | "arraybuffer" | "blob" | "document" | "json" | "text"
        );
        if !valid {
            return Ok(Val::undef());
        }
        let state = self.xhr_state(&key)?;
        let rs = self.u16_prop(state, "readyState")?;
        if rs == LOADING || rs == DONE {
            return Err(self.dom_exception(
                "InvalidStateError",
                "Cannot set responseType while LOADING or DONE",
            ));
        }
        if self.bool_prop(state, "synchronous")? {
            return Err(self.dom_exception(
                "InvalidAccessError",
                "Cannot set responseType on synchronous XMLHttpRequest",
            ));
        }
        let sv = self.new_string(&s)?;
        self.set_str(state, "responseType", sv, true)?;
        Ok(Val::undef())
    }

    #[allow(clippy::too_many_arguments)]
    fn xhr_open(
        &mut self,
        this: Val<'gc>,
        method_arg: Val<'gc>,
        url_arg: Val<'gc>,
        async_arg: Val<'gc>,
        user_arg: Val<'gc>,
        pass_arg: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let key = self.require_xhr_key(this)?;
        if arg_count < 2 {
            return Err(self.type_error(&format!(
                "2 arguments required, but only {arg_count} present"
            )));
        }
        let raw_method = self.to_byte_string(method_arg)?;
        if !is_valid_header_name(&raw_method) {
            return Err(self.dom_exception("SyntaxError", "Invalid HTTP method"));
        }
        if is_forbidden_method(&raw_method) {
            return Err(self.dom_exception("SecurityError", "Forbidden HTTP method"));
        }
        let method = normalize_method_casing(&raw_method);

        let raw_url = self.to_string(url_arg)?;
        let base = self.document_base_url()?;
        let mut parsed = ParsedUrl::parse_with_base(&raw_url, base.as_ref())
            .map_err(|_| self.dom_exception("SyntaxError", "Invalid URL"))?;

        let async_flag = if arg_count < 3 || self.is_undefined(async_arg) {
            true
        } else {
            self.to_boolean(async_arg)?
        };
        if !parsed.cannot_have_username_password_port() {
            if arg_count >= 4 && !self.is_nullish(user_arg) {
                let u = self.to_string(user_arg)?;
                parsed.set_username(&u);
            }
            if arg_count >= 5 && !self.is_nullish(pass_arg) {
                let p = self.to_string(pass_arg)?;
                parsed.set_password(&p);
            }
        }
        let resolved_url = parsed.href();

        self.with_native_roots(|vm| {
            let key_copy = key;
            let state = vm.xhr_state(&key_copy)?;
            let state_root = vm.root_native(state);
            let st = state_root.get(vm);
            if !async_flag {
                let timeout = vm.number_property(st, "timeout")?;
                let resp_type = vm.string_property(st, "responseType")?;
                if timeout != 0.0 || !resp_type.is_empty() {
                    return Err(vm.dom_exception(
                        "InvalidAccessError",
                        "Synchronous XMLHttpRequest cannot be opened with non-zero timeout or responseType",
                    ));
                }
            }
            vm.bump_xhr_gen(st)?;
            vm.set_str(st, "sendFlag", Val::bool(false), true)?;
            vm.set_str(st, "aborted", Val::bool(false), true)?;
            vm.set_str(st, "synchronous", Val::bool(!async_flag), true)?;
            let m_val = vm.new_string(&method)?;
            let u_val = vm.new_string(&resolved_url)?;
            vm.set_str(st, "method", m_val, true)?;
            vm.set_str(st, "url", u_val, true)?;
            let fresh_req = vm.new_array()?;
            vm.set_str(st, "reqHeaders", fresh_req, true)?;
            vm.reset_xhr_response_fields(st)?;

            let prev_rs = vm.u16_prop(st, "readyState")?;
            if prev_rs != OPENED {
                vm.set_str(st, "readyState", Val::number(f64::from(OPENED)), true)?;
                vm.dispatch_xhr_simple_event(&key_copy, "readystatechange")?;
            }
            Ok(Val::undef())
        })
    }

    fn xhr_set_request_header(
        &mut self,
        this: Val<'gc>,
        name_arg: Val<'gc>,
        value_arg: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let key = self.require_xhr_key(this)?;
        if arg_count < 2 {
            return Err(self.type_error(&format!(
                "2 arguments required, but only {arg_count} present"
            )));
        }
        let name = self.to_byte_string(name_arg)?;
        let value = self.to_byte_string(value_arg)?;
        let state = self.xhr_state(&key)?;
        if self.u16_prop(state, "readyState")? != OPENED || self.bool_prop(state, "sendFlag")? {
            return Err(self.dom_exception(
                "InvalidStateError",
                "XMLHttpRequest must be OPENED and not sending",
            ));
        }
        if !is_valid_header_name(&name) {
            return Err(self.dom_exception("SyntaxError", "Invalid header name"));
        }
        let Some(norm_value) = normalize_header_value(&value) else {
            return Err(self.dom_exception("SyntaxError", "Invalid header value"));
        };
        let lower = name.to_ascii_lowercase();
        if is_forbidden_request_header(&lower, &norm_value) {
            return Ok(Val::undef());
        }
        let req_headers = self.get_str(state, "reqHeaders")?;
        let mut pairs = self.load_header_pairs(req_headers)?;
        if let Some((_, existing)) = pairs.iter_mut().find(|(k, _)| k == &lower) {
            existing.push_str(", ");
            existing.push_str(&norm_value);
        } else {
            pairs.push((lower, norm_value));
        }
        let stored = self.store_header_pairs(&pairs)?;
        self.set_str(state, "reqHeaders", stored, true)?;
        Ok(Val::undef())
    }

    fn xhr_override_mime_type(
        &mut self,
        this: Val<'gc>,
        mime_arg: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let key = self.require_xhr_key(this)?;
        if arg_count < 1 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        let raw = self.to_string(mime_arg)?;
        let state = self.xhr_state(&key)?;
        let rs = self.u16_prop(state, "readyState")?;
        if rs == LOADING || rs == DONE {
            return Err(self.dom_exception(
                "InvalidStateError",
                "Cannot overrideMimeType while LOADING or DONE",
            ));
        }
        let stored_mime = if parse_simple_mime_essence(&raw).is_some() {
            raw
        } else {
            "application/octet-stream".to_owned()
        };
        let mv = self.new_string(&stored_mime)?;
        self.set_str(state, "overrideMime", mv, true)?;
        Ok(Val::undef())
    }

    fn xhr_send(
        &mut self,
        this: Val<'gc>,
        body_arg: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let key = self.require_xhr_key(this)?;
        let body_opt = if arg_count > 0 && !self.is_nullish(body_arg) {
            Some(body_arg)
        } else {
            None
        };
        self.with_native_roots(|vm| {
            let this_root = vm.root_native(this);
            let key_copy = key;
            let state = vm.xhr_state(&key_copy)?;
            let state_root = vm.root_native(state);
            let st = state_root.get(vm);

            if vm.u16_prop(st, "readyState")? != OPENED || vm.bool_prop(st, "sendFlag")? {
                return Err(vm.dom_exception(
                    "InvalidStateError",
                    "XMLHttpRequest must be OPENED and not already sending",
                ));
            }
            let method = vm.string_property(st, "method")?;
            let url = vm.string_property(st, "url")?;
            let synchronous = vm.bool_prop(st, "synchronous")?;
            let with_credentials = vm.bool_prop(st, "withCredentials")?;
            let req_headers_val = vm.get_str(st, "reqHeaders")?;
            let mut headers = vm.load_header_pairs(req_headers_val)?;

            let mut req_body = Vec::new();
            let mut has_body = false;
            if !matches!(method.as_str(), "GET" | "HEAD")
                && let Some(b_val) = body_opt
            {
                let (bytes, ct_opt) = vm.extract_xhr_body(b_val)?;
                if let Some(ct) = ct_opt
                    && !headers.iter().any(|(k, _)| k == "content-type")
                {
                    headers.push(("content-type".to_owned(), ct));
                }
                req_body = bytes;
                has_body = true;
            }
            let body_u8 = vm.text_codec_new_uint8_array(req_body.clone())?;
            vm.set_str(st, "pendingBody", body_u8, true)?;
            vm.set_str(st, "hasBody", Val::bool(has_body), true)?;
            let stored_headers = vm.store_header_pairs(&headers)?;
            vm.set_str(st, "reqHeaders", stored_headers, true)?;
            vm.reset_xhr_response_fields(st)?;
            vm.set_str(st, "sendFlag", Val::bool(true), true)?;
            vm.set_str(st, "aborted", Val::bool(false), true)?;
            let send_gen = vm.number_property(st, "gen")?;

            if synchronous {
                let outcome = vm.run_fetch_network(FetchNetworkParams {
                    url,
                    method,
                    headers,
                    body: req_body,
                    mode: "cors".to_owned(),
                    credentials: if with_credentials {
                        "include".to_owned()
                    } else {
                        "same-origin".to_owned()
                    },
                    redirect: "follow".to_owned(),
                    reject_url_credentials: false,
                })?;
                return vm.finish_xhr_sync(&key_copy, state_root.get(vm), send_gen, outcome);
            }

            // Async send (WHATWG XHR §4.5.6): fire `loadstart` and queue network task.
            vm.dispatch_xhr_progress_event(&key_copy, "loadstart", false, 0.0, 0.0)?;
            if !vm.xhr_gen_active(state_root.get(vm), send_gen)? {
                return Ok(Val::undef());
            }
            if has_body {
                let upload = vm.get_str(state_root.get(vm), "upload")?;
                let upload_key = vm.require_xhr_et_key(upload, true)?;
                vm.dispatch_xhr_progress_event(&upload_key, "loadstart", false, 0.0, 0.0)?;
                if !vm.xhr_gen_active(state_root.get(vm), send_gen)? {
                    return Ok(Val::undef());
                }
            }
            let cache = vm.dom_cache_value()?;
            let task_fn = vm.get_str(cache, KEY_XHR_TASK_FN)?;
            vm.queue_event_loop_task(task_fn, &[this_root.get(vm), Val::number(send_gen)])?;
            Ok(Val::undef())
        })
    }

    fn xhr_task_run(
        &mut self,
        xhr_val: Val<'gc>,
        expected_gen: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let Ok(key) = self.require_xhr_key(xhr_val) else {
            return Ok(Val::undef());
        };
        let send_gen = self.to_number(expected_gen)?;
        self.with_native_roots(|vm| {
            let key_copy = key;
            let state = vm.xhr_state(&key_copy)?;
            let state_root = vm.root_native(state);
            let st = state_root.get(vm);
            if !vm.xhr_gen_active(st, send_gen)? || !vm.bool_prop(st, "sendFlag")? {
                return Ok(Val::undef());
            }
            let url = vm.string_property(st, "url")?;
            let method = vm.string_property(st, "method")?;
            let with_credentials = vm.bool_prop(st, "withCredentials")?;
            let req_headers_val = vm.get_str(st, "reqHeaders")?;
            let headers = vm.load_header_pairs(req_headers_val)?;
            let has_body = vm.bool_prop(st, "hasBody")?;
            let pending_body = if has_body {
                let bv = vm.get_str(st, "pendingBody")?;
                if vm.is_nullish(bv) {
                    Vec::new()
                } else {
                    vm.text_codec_buffer_source(bv)?
                }
            } else {
                Vec::new()
            };
            let req_len = pending_body.len() as f64;
            let params = FetchNetworkParams {
                url,
                method,
                headers,
                body: pending_body,
                mode: "cors".to_owned(),
                credentials: if with_credentials {
                    "include".to_owned()
                } else {
                    "same-origin".to_owned()
                },
                redirect: "follow".to_owned(),
                reject_url_credentials: false,
            };
            let can_async = vm.fetch_host.as_ref().is_some_and(|h| h.supports_async())
                && (params.url.starts_with("http:") || params.url.starts_with("https:"));
            if can_async {
                if vm
                    .start_async_xhr_hop(key_copy.clone(), send_gen, has_body, req_len, params)?
                    .is_err()
                {
                    vm.xhr_on_net_failed(&key_copy, send_gen)?;
                }
                return Ok(Val::undef());
            }
            let outcome = vm.run_fetch_network(params)?;
            let st = state_root.get(vm);
            if !vm.xhr_gen_active(st, send_gen)? {
                return Ok(Val::undef());
            }

            match outcome {
                FetchNetworkOutcome::Response {
                    final_url,
                    status,
                    status_text,
                    headers: resp_headers,
                    body,
                    ..
                } => {
                    if has_body {
                        let upload = vm.get_str(st, "upload")?;
                        let upload_key = vm.require_xhr_et_key(upload, true)?;
                        let computable = req_len > 0.0;
                        vm.dispatch_xhr_progress_event(
                            &upload_key,
                            "progress",
                            computable,
                            req_len,
                            req_len,
                        )?;
                        if !vm.xhr_gen_active(state_root.get(vm), send_gen)? {
                            return Ok(Val::undef());
                        }
                        vm.dispatch_xhr_progress_event(
                            &upload_key,
                            "load",
                            computable,
                            req_len,
                            req_len,
                        )?;
                        if !vm.xhr_gen_active(state_root.get(vm), send_gen)? {
                            return Ok(Val::undef());
                        }
                        vm.dispatch_xhr_progress_event(
                            &upload_key,
                            "loadend",
                            computable,
                            req_len,
                            req_len,
                        )?;
                        if !vm.xhr_gen_active(state_root.get(vm), send_gen)? {
                            return Ok(Val::undef());
                        }
                    }

                    let st = state_root.get(vm);
                    vm.store_xhr_response_metadata(
                        st,
                        &final_url,
                        status,
                        &status_text,
                        &resp_headers,
                    )?;
                    vm.set_str(
                        st,
                        "readyState",
                        Val::number(f64::from(HEADERS_RECEIVED)),
                        true,
                    )?;
                    vm.dispatch_xhr_simple_event(&key_copy, "readystatechange")?;
                    if !vm.xhr_gen_active(state_root.get(vm), send_gen)? {
                        return Ok(Val::undef());
                    }

                    let body_len = body.len() as f64;
                    let computable = body_len > 0.0;
                    let bytes_u8 = vm.text_codec_new_uint8_array(body)?;
                    vm.set_str(state_root.get(vm), "respBytes", bytes_u8, true)?;
                    if body_len > 0.0 {
                        vm.set_str(
                            state_root.get(vm),
                            "readyState",
                            Val::number(f64::from(LOADING)),
                            true,
                        )?;
                        vm.dispatch_xhr_simple_event(&key_copy, "readystatechange")?;
                        if !vm.xhr_gen_active(state_root.get(vm), send_gen)? {
                            return Ok(Val::undef());
                        }
                        vm.dispatch_xhr_progress_event(
                            &key_copy, "progress", computable, body_len, body_len,
                        )?;
                        if !vm.xhr_gen_active(state_root.get(vm), send_gen)? {
                            return Ok(Val::undef());
                        }
                    }

                    let st = state_root.get(vm);
                    vm.set_str(st, "sendFlag", Val::bool(false), true)?;
                    vm.set_str(st, "readyState", Val::number(f64::from(DONE)), true)?;
                    vm.dispatch_xhr_simple_event(&key_copy, "readystatechange")?;
                    if !vm.xhr_gen_active(state_root.get(vm), send_gen)? {
                        return Ok(Val::undef());
                    }
                    vm.dispatch_xhr_progress_event(
                        &key_copy, "load", computable, body_len, body_len,
                    )?;
                    if !vm.xhr_gen_active(state_root.get(vm), send_gen)? {
                        return Ok(Val::undef());
                    }
                    vm.dispatch_xhr_progress_event(
                        &key_copy, "loadend", computable, body_len, body_len,
                    )?;
                    Ok(Val::undef())
                }
                FetchNetworkOutcome::Error(_)
                | FetchNetworkOutcome::Opaque
                | FetchNetworkOutcome::OpaqueRedirect { .. } => {
                    let st = state_root.get(vm);
                    vm.mark_xhr_network_error(st)?;
                    vm.set_str(st, "sendFlag", Val::bool(false), true)?;
                    vm.set_str(st, "readyState", Val::number(f64::from(DONE)), true)?;
                    vm.dispatch_xhr_simple_event(&key_copy, "readystatechange")?;
                    if !vm.xhr_gen_active(state_root.get(vm), send_gen)? {
                        return Ok(Val::undef());
                    }
                    vm.dispatch_xhr_progress_event(&key_copy, "error", false, 0.0, 0.0)?;
                    if !vm.xhr_gen_active(state_root.get(vm), send_gen)? {
                        return Ok(Val::undef());
                    }
                    vm.dispatch_xhr_progress_event(&key_copy, "loadend", false, 0.0, 0.0)?;
                    Ok(Val::undef())
                }
            }
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn xhr_on_net_head(
        &mut self,
        key: &str,
        send_gen: f64,
        has_body: bool,
        req_len: f64,
        final_url: &str,
        status: u16,
        status_text: &str,
        resp_headers: &HeaderList,
    ) -> Result<bool, Fail<'gc>> {
        self.with_native_roots(|vm| {
            let state = vm.xhr_state(key)?;
            let state_root = vm.root_native(state);
            let st = state_root.get(vm);
            if !vm.xhr_gen_active(st, send_gen)? {
                return Ok(false);
            }
            if has_body {
                let upload = vm.get_str(st, "upload")?;
                let upload_key = vm.require_xhr_et_key(upload, true)?;
                let computable = req_len > 0.0;
                for ev in ["progress", "load", "loadend"] {
                    vm.dispatch_xhr_progress_event(&upload_key, ev, computable, req_len, req_len)?;
                    if !vm.xhr_gen_active(state_root.get(vm), send_gen)? {
                        return Ok(false);
                    }
                }
            }
            let st = state_root.get(vm);
            vm.store_xhr_response_metadata(st, final_url, status, status_text, resp_headers)?;
            vm.set_str(
                st,
                "readyState",
                Val::number(f64::from(HEADERS_RECEIVED)),
                true,
            )?;
            vm.dispatch_xhr_simple_event(key, "readystatechange")?;
            vm.xhr_gen_active(state_root.get(vm), send_gen)
        })
    }

    pub(crate) fn xhr_on_net_data(
        &mut self,
        key: &str,
        send_gen: f64,
        body_snapshot: Vec<u8>,
        expected_total: f64,
    ) -> Result<bool, Fail<'gc>> {
        self.with_native_roots(|vm| {
            let state = vm.xhr_state(key)?;
            let state_root = vm.root_native(state);
            let st = state_root.get(vm);
            if !vm.xhr_gen_active(st, send_gen)? {
                return Ok(false);
            }
            let loaded = body_snapshot.len() as f64;
            let bytes_u8 = vm.text_codec_new_uint8_array(body_snapshot)?;
            let st = state_root.get(vm);
            vm.set_str(st, "respBytes", bytes_u8, true)?;
            vm.set_str(st, "readyState", Val::number(f64::from(LOADING)), true)?;
            vm.dispatch_xhr_simple_event(key, "readystatechange")?;
            if !vm.xhr_gen_active(state_root.get(vm), send_gen)? {
                return Ok(false);
            }
            let computable = expected_total > 0.0;
            vm.dispatch_xhr_progress_event(key, "progress", computable, loaded, expected_total)?;
            vm.xhr_gen_active(state_root.get(vm), send_gen)
        })
    }

    pub(crate) fn xhr_on_net_end(
        &mut self,
        key: &str,
        send_gen: f64,
        body: Vec<u8>,
        expected_total: f64,
    ) -> Result<(), Fail<'gc>> {
        self.with_native_roots(|vm| {
            let state = vm.xhr_state(key)?;
            let state_root = vm.root_native(state);
            let st = state_root.get(vm);
            if !vm.xhr_gen_active(st, send_gen)? {
                return Ok(());
            }
            let body_len = body.len() as f64;
            let computable = expected_total > 0.0 || body_len > 0.0;
            let total = if expected_total > 0.0 {
                expected_total
            } else {
                body_len
            };
            let bytes_u8 = vm.text_codec_new_uint8_array(body)?;
            let st = state_root.get(vm);
            vm.set_str(st, "respBytes", bytes_u8, true)?;
            vm.set_str(st, "sendFlag", Val::bool(false), true)?;
            vm.set_str(st, "readyState", Val::number(f64::from(DONE)), true)?;
            vm.dispatch_xhr_simple_event(key, "readystatechange")?;
            if !vm.xhr_gen_active(state_root.get(vm), send_gen)? {
                return Ok(());
            }
            vm.dispatch_xhr_progress_event(key, "load", computable, body_len, total)?;
            if !vm.xhr_gen_active(state_root.get(vm), send_gen)? {
                return Ok(());
            }
            vm.dispatch_xhr_progress_event(key, "loadend", computable, body_len, total)?;
            Ok(())
        })
    }

    pub(crate) fn xhr_on_net_failed(&mut self, key: &str, send_gen: f64) -> Result<(), Fail<'gc>> {
        self.with_native_roots(|vm| {
            let state = vm.xhr_state(key)?;
            let state_root = vm.root_native(state);
            let st = state_root.get(vm);
            if !vm.xhr_gen_active(st, send_gen)? {
                return Ok(());
            }
            vm.mark_xhr_network_error(st)?;
            vm.set_str(st, "sendFlag", Val::bool(false), true)?;
            vm.set_str(st, "readyState", Val::number(f64::from(DONE)), true)?;
            vm.dispatch_xhr_simple_event(key, "readystatechange")?;
            if !vm.xhr_gen_active(state_root.get(vm), send_gen)? {
                return Ok(());
            }
            vm.dispatch_xhr_progress_event(key, "error", false, 0.0, 0.0)?;
            if !vm.xhr_gen_active(state_root.get(vm), send_gen)? {
                return Ok(());
            }
            vm.dispatch_xhr_progress_event(key, "loadend", false, 0.0, 0.0)?;
            Ok(())
        })
    }

    fn finish_xhr_sync(
        &mut self,
        key: &str,
        st: Val<'gc>,
        send_gen: f64,
        outcome: FetchNetworkOutcome,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let state_root = self.root_native(st);
        match outcome {
            FetchNetworkOutcome::Response {
                final_url,
                status,
                status_text,
                headers,
                body,
                ..
            } => {
                let body_len = body.len() as f64;
                let computable = body_len > 0.0;
                self.store_xhr_response_metadata(st, &final_url, status, &status_text, &headers)?;
                let bytes_u8 = self.text_codec_new_uint8_array(body)?;
                let st_cur = state_root.get(self);
                self.set_str(st_cur, "respBytes", bytes_u8, true)?;
                self.set_str(st_cur, "sendFlag", Val::bool(false), true)?;
                self.set_str(st_cur, "readyState", Val::number(f64::from(DONE)), true)?;
                self.dispatch_xhr_simple_event(key, "readystatechange")?;
                if !self.xhr_gen_active(state_root.get(self), send_gen)? {
                    return Ok(Val::undef());
                }
                self.dispatch_xhr_progress_event(key, "load", computable, body_len, body_len)?;
                if !self.xhr_gen_active(state_root.get(self), send_gen)? {
                    return Ok(Val::undef());
                }
                self.dispatch_xhr_progress_event(key, "loadend", computable, body_len, body_len)?;
                Ok(Val::undef())
            }
            FetchNetworkOutcome::Error(msg) => {
                self.mark_xhr_network_error(st)?;
                let st_cur = state_root.get(self);
                self.set_str(st_cur, "sendFlag", Val::bool(false), true)?;
                self.set_str(st_cur, "readyState", Val::number(f64::from(DONE)), true)?;
                self.dispatch_xhr_simple_event(key, "readystatechange")?;
                if self.xhr_gen_active(state_root.get(self), send_gen)? {
                    self.dispatch_xhr_progress_event(key, "error", false, 0.0, 0.0)?;
                }
                if self.xhr_gen_active(state_root.get(self), send_gen)? {
                    self.dispatch_xhr_progress_event(key, "loadend", false, 0.0, 0.0)?;
                }
                Err(self.dom_exception("NetworkError", &msg))
            }
            FetchNetworkOutcome::Opaque | FetchNetworkOutcome::OpaqueRedirect { .. } => {
                self.mark_xhr_network_error(st)?;
                let st_cur = state_root.get(self);
                self.set_str(st_cur, "sendFlag", Val::bool(false), true)?;
                self.set_str(st_cur, "readyState", Val::number(f64::from(DONE)), true)?;
                Err(self.dom_exception("NetworkError", "Cross-origin synchronous request failed"))
            }
        }
    }

    fn xhr_abort(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let key = self.require_xhr_key(this)?;
        self.with_native_roots(|vm| {
            let key_copy = key;
            let state = vm.xhr_state(&key_copy)?;
            let state_root = vm.root_native(state);
            let st = state_root.get(vm);
            let rs = vm.u16_prop(st, "readyState")?;
            let sending = vm.bool_prop(st, "sendFlag")?;
            vm.bump_xhr_gen(st)?;
            vm.set_str(st, "aborted", Val::bool(true), true)?;
            vm.cancel_xhr_fetch(&key_copy)?;

            let active_fetch = (rs == OPENED && sending) || rs == HEADERS_RECEIVED || rs == LOADING;
            if active_fetch {
                vm.mark_xhr_network_error(st)?;
                vm.set_str(st, "sendFlag", Val::bool(false), true)?;
                vm.set_str(st, "readyState", Val::number(f64::from(DONE)), true)?;
                vm.dispatch_xhr_simple_event(&key_copy, "readystatechange")?;
                vm.dispatch_xhr_progress_event(&key_copy, "abort", false, 0.0, 0.0)?;
                vm.dispatch_xhr_progress_event(&key_copy, "loadend", false, 0.0, 0.0)?;
            }
            let st = state_root.get(vm);
            vm.set_str(st, "readyState", Val::number(f64::from(UNSENT)), true)?;
            vm.mark_xhr_network_error(st)?;
            Ok(Val::undef())
        })
    }

    fn xhr_response_url(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let key = self.require_xhr_key(this)?;
        let state = self.xhr_state(&key)?;
        self.get_str(state, "responseURL")
    }

    fn xhr_status(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let key = self.require_xhr_key(this)?;
        let state = self.xhr_state(&key)?;
        self.get_str(state, "status")
    }

    fn xhr_status_text(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let key = self.require_xhr_key(this)?;
        let state = self.xhr_state(&key)?;
        self.get_str(state, "statusText")
    }

    fn xhr_get_response_header(
        &mut self,
        this: Val<'gc>,
        name_arg: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let key = self.require_xhr_key(this)?;
        if arg_count < 1 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        let name = self.to_byte_string(name_arg)?;
        let state = self.xhr_state(&key)?;
        let rs = self.u16_prop(state, "readyState")?;
        if rs < HEADERS_RECEIVED || self.bool_prop(state, "networkError")? {
            return Ok(Val::null());
        }
        let lower = name.to_ascii_lowercase();
        let headers_val = self.get_str(state, "respHeaders")?;
        let pairs = self.load_header_pairs(headers_val)?;
        let matched: Vec<&str> = pairs
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case(&lower))
            .map(|(_, v)| v.as_str())
            .collect();
        if matched.is_empty() {
            Ok(Val::null())
        } else {
            self.new_string(&matched.join(", "))
        }
    }

    fn xhr_get_all_response_headers(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let key = self.require_xhr_key(this)?;
        let state = self.xhr_state(&key)?;
        let rs = self.u16_prop(state, "readyState")?;
        if rs < HEADERS_RECEIVED || self.bool_prop(state, "networkError")? {
            return self.new_string("");
        }
        let headers_val = self.get_str(state, "respHeaders")?;
        let mut pairs = self.load_header_pairs(headers_val)?;
        pairs.sort_by(|a, b| a.0.cmp(&b.0));
        let mut out = String::new();
        for (k, v) in pairs {
            out.push_str(&k);
            out.push_str(": ");
            out.push_str(&v);
            out.push_str("\r\n");
        }
        self.new_string(&out)
    }

    fn xhr_response_text_get(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let key = self.require_xhr_key(this)?;
        let state = self.xhr_state(&key)?;
        let resp_type = self.string_property(state, "responseType")?;
        if !resp_type.is_empty() && resp_type != "text" {
            return Err(self.dom_exception(
                "InvalidStateError",
                "responseText is only available when responseType is '' or 'text'",
            ));
        }
        let rs = self.u16_prop(state, "readyState")?;
        if (rs != LOADING && rs != DONE) || self.bool_prop(state, "networkError")? {
            return self.new_string("");
        }
        let text = self.decode_xhr_text(state)?;
        self.new_string(&text)
    }

    fn xhr_response_xml_get(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let key = self.require_xhr_key(this)?;
        let state = self.xhr_state(&key)?;
        let resp_type = self.string_property(state, "responseType")?;
        if !resp_type.is_empty() && resp_type != "document" {
            return Err(self.dom_exception(
                "InvalidStateError",
                "responseXML is only available when responseType is '' or 'document'",
            ));
        }
        if self.u16_prop(state, "readyState")? != DONE || self.bool_prop(state, "networkError")? {
            return Ok(Val::null());
        }
        self.xhr_document_response(state)
    }

    fn xhr_response_get(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let key = self.require_xhr_key(this)?;
        let state = self.xhr_state(&key)?;
        let resp_type = self.string_property(state, "responseType")?;
        let rs = self.u16_prop(state, "readyState")?;
        let net_err = self.bool_prop(state, "networkError")?;

        if resp_type.is_empty() || resp_type == "text" {
            if (rs != LOADING && rs != DONE) || net_err {
                return self.new_string("");
            }
            let text = self.decode_xhr_text(state)?;
            return self.new_string(&text);
        }
        if rs != DONE || net_err {
            return Ok(Val::null());
        }
        let cached = self.get_str(state, "cachedResponse")?;
        if !self.is_undefined(cached) {
            return Ok(cached);
        }

        let bytes = self.load_xhr_resp_bytes(state)?;
        let value = match resp_type.as_str() {
            "arraybuffer" => self.alloc_array_buffer(bytes)?,
            "blob" => {
                let mime = normalize_blob_mime(&self.effective_xhr_mime(state)?);
                self.alloc_blob_object(bytes, &mime)?
            }
            "json" => {
                let stripped = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(&bytes);
                let text = String::from_utf8_lossy(stripped);
                match parse_json_value(self, &text) {
                    Ok(v) => v,
                    Err(Fail::Throw(_)) => Val::null(),
                    Err(fail) => return Err(fail),
                }
            }
            "document" => self.xhr_document_response(state)?,
            _ => Val::null(),
        };
        self.set_str(state, "cachedResponse", value, true)?;
        Ok(value)
    }

    fn xhr_document_response(&mut self, state: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cached = self.get_str(state, "cachedDoc")?;
        if !self.is_undefined(cached) {
            return Ok(cached);
        }
        let mime_raw = self.effective_xhr_mime(state)?;
        let essence = parse_simple_mime_essence(&mime_raw).unwrap_or_default();
        let is_html = essence == "text/html";
        let is_xml = essence == "text/xml"
            || essence == "application/xml"
            || essence == "application/xhtml+xml"
            || essence.ends_with("+xml");
        if !is_html && !is_xml {
            self.set_str(state, "cachedDoc", Val::null(), true)?;
            return Ok(Val::null());
        }
        let resp_type = self.string_property(state, "responseType")?;
        if is_html && resp_type != "document" {
            self.set_str(state, "cachedDoc", Val::null(), true)?;
            return Ok(Val::null());
        }
        let text = self.decode_xhr_text(state)?;
        let handle = if is_html {
            self.dom_host_call(|h| h.parse_html_document(&text))
        } else {
            self.dom_host_call(|h| h.parse_xml_document(&text, "application/xml"))
        };
        let doc = match handle {
            Ok(h) => self.dom_wrap(h)?,
            Err(_) => Val::null(),
        };
        self.set_str(state, "cachedDoc", doc, true)?;
        Ok(doc)
    }

    fn effective_xhr_mime(&mut self, state: Val<'gc>) -> Result<String, Fail<'gc>> {
        let ov = self.get_str(state, "overrideMime")?;
        if let Some(s) = self.primitive_string(ov)?
            && !s.is_empty()
        {
            return Ok(s);
        }
        let headers_val = self.get_str(state, "respHeaders")?;
        let pairs = self.load_header_pairs(headers_val)?;
        if let Some((_, ct)) = pairs
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
        {
            return Ok(ct.clone());
        }
        Ok("text/xml".to_owned())
    }

    fn decode_xhr_text(&mut self, state: Val<'gc>) -> Result<String, Fail<'gc>> {
        let bytes = self.load_xhr_resp_bytes(state)?;
        let mime = self.effective_xhr_mime(state)?;
        if let Some(fallback) = extract_mime_charset(&mime).and_then(encoding_for_label) {
            return Ok(decode_with_bom_sniffing(&bytes, fallback).text);
        }
        Ok(utf8_decode(&bytes))
    }

    fn load_xhr_resp_bytes(&mut self, state: Val<'gc>) -> Result<Vec<u8>, Fail<'gc>> {
        let bv = self.get_str(state, "respBytes")?;
        if self.is_nullish(bv) {
            Ok(Vec::new())
        } else {
            self.text_codec_buffer_source(bv)
        }
    }

    fn extract_xhr_body(&mut self, body: Val<'gc>) -> Result<(Vec<u8>, Option<String>), Fail<'gc>> {
        if let Some(cell) = body.cell
            && self.kind(cell)? == KIND_DOM_NODE
        {
            let handle = self.dom_handle(body)?;
            let is_doc = self.dom_host_call(|h| Ok(h.node_type(handle)? == 9))?;
            if is_doc {
                let (is_html, doc_el) = self
                    .dom_host_call(|h| Ok((h.document_is_html(handle)?, h.document_element()?)))?;
                let serialized = if let Some(el) = doc_el {
                    self.dom_host_call(|h| h.outer_html(el))?
                } else {
                    String::new()
                };
                let ct = if is_html {
                    "text/html;charset=UTF-8"
                } else {
                    "application/xml;charset=UTF-8"
                };
                return Ok((serialized.into_bytes(), Some(ct.to_owned())));
            }
        }
        self.extract_body_bytes_sync(body)
    }

    fn store_xhr_response_metadata(
        &mut self,
        st: Val<'gc>,
        final_url: &str,
        status: u16,
        status_text: &str,
        headers: &[(String, String)],
    ) -> Result<(), Fail<'gc>> {
        let uv = self.new_string(final_url)?;
        let stv = self.new_string(status_text)?;
        let hv = self.store_header_pairs(headers)?;
        self.set_str(st, "responseURL", uv, true)?;
        self.set_str(st, "status", Val::number(f64::from(status)), true)?;
        self.set_str(st, "statusText", stv, true)?;
        self.set_str(st, "respHeaders", hv, true)?;
        self.set_str(st, "cachedResponse", Val::undef(), true)?;
        self.set_str(st, "cachedDoc", Val::undef(), true)?;
        Ok(())
    }

    fn reset_xhr_response_fields(&mut self, st: Val<'gc>) -> Result<(), Fail<'gc>> {
        self.mark_xhr_network_error(st)?;
        self.set_str(st, "networkError", Val::bool(false), true)
    }

    fn mark_xhr_network_error(&mut self, st: Val<'gc>) -> Result<(), Fail<'gc>> {
        let empty = self.new_string("")?;
        let fresh = self.new_array()?;
        self.set_str(st, "networkError", Val::bool(true), true)?;
        self.set_str(st, "responseURL", empty, true)?;
        self.set_str(st, "status", Val::number(0.0), true)?;
        self.set_str(st, "statusText", empty, true)?;
        self.set_str(st, "respHeaders", fresh, true)?;
        self.set_str(st, "respBytes", Val::undef(), true)?;
        self.set_str(st, "cachedResponse", Val::undef(), true)?;
        self.set_str(st, "cachedDoc", Val::undef(), true)?;
        Ok(())
    }

    fn dispatch_xhr_simple_event(&mut self, key: &str, event_type: &str) -> Result<(), Fail<'gc>> {
        let proto = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_EVENT_PROTO_ROOT)
            .map_err(fail_gc)?;
        let time_stamp = self.dom_event_next_time_stamp()?;
        let cell = self.alloc_with(|token| {
            let mut c = JsCell::blank(KIND_DOM_EVENT);
            c.set_proto(token.field(proto));
            c.set_primitive_id(FLAG_INITIALIZED | FLAG_TRUSTED);
            c.assign_text(event_type);
            c.set_number(time_stamp);
            c
        })?;
        let event = Val::from_cell(cell);
        self.dom_event_attach_own_is_trusted(event)?;
        let _ = self.dom_dispatch_path_host_trusted(event, &[key.to_owned()])?;
        Ok(())
    }

    fn dispatch_xhr_progress_event(
        &mut self,
        key: &str,
        event_type: &str,
        length_computable: bool,
        loaded: f64,
        total: f64,
    ) -> Result<(), Fail<'gc>> {
        let event = self.alloc_progress_event(
            event_type,
            FLAG_INITIALIZED | FLAG_TRUSTED,
            length_computable,
            loaded,
            total,
        )?;
        let _ = self.dom_dispatch_path_host_trusted(event, &[key.to_owned()])?;
        Ok(())
    }

    fn bump_xhr_gen(&mut self, st: Val<'gc>) -> Result<(), Fail<'gc>> {
        let cur = self.number_property(st, "gen")?;
        self.set_str(st, "gen", Val::number(cur + 1.0), true)
    }

    fn xhr_gen_active(&mut self, st: Val<'gc>, expected: f64) -> Result<bool, Fail<'gc>> {
        Ok(self.number_property(st, "gen")? == expected && !self.bool_prop(st, "aborted")?)
    }

    fn bool_prop(&mut self, obj: Val<'gc>, name: &str) -> Result<bool, Fail<'gc>> {
        let v = self.get_str(obj, name)?;
        self.to_boolean(v)
    }

    fn u16_prop(&mut self, obj: Val<'gc>, name: &str) -> Result<u16, Fail<'gc>> {
        let n = self.number_property(obj, name)?;
        Ok(n.clamp(0.0, f64::from(u16::MAX)) as u16)
    }

    fn store_header_pairs(&mut self, pairs: &[(String, String)]) -> Result<Val<'gc>, Fail<'gc>> {
        let arr = self.new_array()?;
        let arr_root = self.root_native(arr);
        for (idx, (k, v)) in pairs.iter().enumerate() {
            let pair = self.new_array()?;
            let pair_root = self.root_native(pair);
            let kv = self.new_string(k)?;
            self.set_str(pair_root.get(self), "0", kv, true)?;
            let vv = self.new_string(v)?;
            self.set_str(pair_root.get(self), "1", vv, true)?;
            self.set_str(
                arr_root.get(self),
                &idx.to_string(),
                pair_root.get(self),
                true,
            )?;
        }
        Ok(arr_root.get(self))
    }

    fn load_header_pairs(&mut self, arr: Val<'gc>) -> Result<HeaderList, Fail<'gc>> {
        let len_val = self.get_str(arr, "length")?;
        let len = usize::try_from(self.to_index(len_val)?).unwrap_or(0);
        let mut out = Vec::with_capacity(len);
        for idx in 0..len {
            let pair = self.get_str(arr, &idx.to_string())?;
            let k = self.string_property(pair, "0")?;
            let v = self.string_property(pair, "1")?;
            out.push((k, v));
        }
        Ok(out)
    }
}

fn to_uint64_clamp(n: f64) -> f64 {
    if !n.is_finite() || n <= 0.0 {
        0.0
    } else {
        n.trunc().min(9_007_199_254_740_991.0)
    }
}

fn extract_mime_charset(mime: &str) -> Option<&str> {
    let (_, params) = mime.split_once(';')?;
    for seg in params.split(';') {
        let trimmed = seg.trim();
        let Some((k, v)) = trimmed.split_once('=') else {
            continue;
        };
        if k.trim().eq_ignore_ascii_case("charset") {
            return Some(v.trim().trim_matches('"'));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::super::dom_traversal_test_host::TraversalDom;
    use crate::{FetchHost, HostFetchRequest, HostFetchResponse, Realm, VmError, test_config};

    type FetchHandlerFn = Box<dyn FnMut(&HostFetchRequest) -> Result<HostFetchResponse, String>>;

    struct MockFetchHost {
        handler: FetchHandlerFn,
    }

    impl FetchHost for MockFetchHost {
        fn fetch(&mut self, request: &HostFetchRequest) -> Result<HostFetchResponse, String> {
            (self.handler)(request)
        }
    }

    fn xhr_realm<F>(handler: F) -> Result<Realm, VmError>
    where
        F: FnMut(&HostFetchRequest) -> Result<HostFetchResponse, String> + 'static,
    {
        let mut realm = Realm::with_config(test_config())?;
        realm.install_dom(Box::new(TraversalDom::new()))?;
        realm.set_url_base("https://example.test/app/index.html")?;
        realm.install_fetch_host(Box::new(MockFetchHost {
            handler: Box::new(handler),
        }));
        Ok(realm)
    }

    fn eval(realm: &mut Realm, src: &str) -> Result<String, VmError> {
        Ok(realm.eval(src)?.value)
    }

    #[test]
    fn xhr_inheritance_constants_and_progress_event() -> Result<(), VmError> {
        let mut realm = xhr_realm(|_| Err("unused".to_owned()))?;
        let out = eval(
            &mut realm,
            r"
            const x = new XMLHttpRequest();
            const pe = new ProgressEvent('progress', { lengthComputable: true, loaded: 42, total: 100 });
            JSON.stringify([
                x instanceof XMLHttpRequest,
                x instanceof XMLHttpRequestEventTarget,
                x instanceof EventTarget,
                x.upload instanceof XMLHttpRequestUpload,
                x.upload instanceof XMLHttpRequestEventTarget,
                XMLHttpRequest.UNSENT,
                XMLHttpRequest.OPENED,
                XMLHttpRequest.HEADERS_RECEIVED,
                XMLHttpRequest.LOADING,
                XMLHttpRequest.DONE,
                x.UNSENT,
                x.DONE,
                x.readyState,
                pe instanceof Event,
                pe instanceof ProgressEvent,
                pe.lengthComputable,
                pe.loaded,
                pe.total,
            ])
            ",
        )?;
        assert_eq!(
            out,
            "[true,true,true,true,true,0,1,2,3,4,0,4,0,true,true,true,42,100]"
        );
        Ok(())
    }

    #[test]
    fn xhr_async_get_json_and_lifecycle_events() -> Result<(), VmError> {
        let mut realm = xhr_realm(|req| {
            assert_eq!(req.url, "https://example.test/api/data.json");
            assert_eq!(req.method, "GET");
            assert!(
                req.headers
                    .iter()
                    .any(|(k, v)| k == "x-custom" && v == "one, two")
            );
            assert!(!req.headers.iter().any(|(k, _)| k == "cookie"));
            Ok(HostFetchResponse {
                url: req.url.clone(),
                status: 200,
                status_text: "OK".to_owned(),
                headers: vec![
                    ("Content-Type".to_owned(), "application/json".to_owned()),
                    ("X-Reply".to_owned(), "ok".to_owned()),
                    ("Set-Cookie".to_owned(), "secret=1".to_owned()),
                ],
                body: br#"{"hello":"world"}"#.to_vec(),
                redirected: false,
                response_type: None,
            })
        })?;

        eval(
            &mut realm,
            r"
            var log = [];
            var xhr = new XMLHttpRequest();
            xhr.responseType = 'json';
            xhr.onreadystatechange = function () { log.push('rs:' + xhr.readyState); };
            xhr.onloadstart = function () { log.push('loadstart'); };
            xhr.onprogress = function (e) { log.push('progress:' + e.lengthComputable + ':' + e.loaded + ':' + e.total); };
            xhr.onload = function (e) { log.push('load:' + (e instanceof ProgressEvent) + ':' + xhr.status + ':' + xhr.response.hello); };
            xhr.onloadend = function () { log.push('loadend'); };
            xhr.open('get', '/api/data.json');
            xhr.setRequestHeader('X-Custom', 'one');
            xhr.setRequestHeader('x-custom', 'two');
            xhr.setRequestHeader('Cookie', 'forbidden=1');
            xhr.send();
            ",
        )?;
        assert_eq!(eval(&mut realm, "xhr.readyState")?, "1");

        let outcome = realm.run_due_timers(0)?;
        assert!(outcome.errors.is_empty(), "{:?}", outcome.errors);
        assert_eq!(
            eval(&mut realm, "JSON.stringify(log)")?,
            r#"["rs:1","loadstart","rs:2","rs:3","progress:true:17:17","rs:4","load:true:200:world","loadend"]"#
        );
        assert_eq!(eval(&mut realm, "xhr.getResponseHeader('x-reply')")?, "ok");
        assert_eq!(
            eval(&mut realm, "xhr.getResponseHeader('set-cookie') === null")?,
            "true"
        );
        assert_eq!(
            eval(&mut realm, "xhr.getAllResponseHeaders()")?,
            "content-type: application/json\r\nx-reply: ok\r\n"
        );
        assert_eq!(eval(&mut realm, "xhr.response === xhr.response")?, "true");
        Ok(())
    }

    #[test]
    fn xhr_sync_get_post_abort_and_binary_responses() -> Result<(), VmError> {
        let mut realm = xhr_realm(|req| match req.url.as_str() {
            "https://example.test/sync" => Ok(HostFetchResponse {
                url: req.url.clone(),
                status: 201,
                status_text: "Created".to_owned(),
                headers: vec![("content-type".to_owned(), "text/plain".to_owned())],
                body: format!("{}:{}", req.method, String::from_utf8_lossy(&req.body)).into_bytes(),
                redirected: false,
                response_type: None,
            }),
            "https://cross.example/blocked" => Ok(HostFetchResponse {
                url: req.url.clone(),
                status: 200,
                status_text: "OK".to_owned(),
                headers: vec![],
                body: b"secret".to_vec(),
                redirected: false,
                response_type: None,
            }),
            _ => Err("network down".to_owned()),
        })?;

        let sync_res = eval(
            &mut realm,
            r"
            const s = new XMLHttpRequest();
            s.open('POST', '/sync', false);
            s.send('payload');
            [s.readyState, s.status, s.statusText, s.responseText].join('|')
            ",
        )?;
        assert_eq!(sync_res, "4|201|Created|POST:payload");

        let cors_err = eval(
            &mut realm,
            r"
            const c = new XMLHttpRequest();
            let errFired = false;
            c.onerror = () => { errFired = true; };
            c.open('GET', 'https://cross.example/blocked');
            c.send();
            errFired
            ",
        )?;
        assert_eq!(cors_err, "false");
        let _ = realm.run_due_timers(0)?;
        assert_eq!(
            eval(&mut realm, "[errFired, c.status, c.readyState].join(',')")?,
            "true,0,4"
        );

        let data_res = eval(
            &mut realm,
            r"
            const d = new XMLHttpRequest();
            d.responseType = 'arraybuffer';
            d.open('GET', 'data:text/plain;base64,SGVsbG8=');
            d.send();
            ",
        )?;
        let _ = data_res;
        let _ = realm.run_due_timers(0)?;
        assert_eq!(
            eval(
                &mut realm,
                "new TextDecoder().decode(new Uint8Array(d.response))"
            )?,
            "Hello"
        );

        let abort_res = eval(
            &mut realm,
            r"
            const a = new XMLHttpRequest();
            let abortEvents = [];
            a.onabort = () => abortEvents.push('abort');
            a.onloadend = () => abortEvents.push('loadend');
            a.open('GET', '/sync');
            a.send();
            a.abort();
            [a.readyState, abortEvents.join(',')].join('|')
            ",
        )?;
        let _ = realm.run_due_timers(0)?;
        assert_eq!(abort_res, "0|abort,loadend");

        let invalid_method = eval(
            &mut realm,
            r"
            const m = new XMLHttpRequest();
            let caught = '';
            try { m.open('TRACE', '/sync'); } catch (e) { caught = e.name + ':' + (e instanceof DOMException); }
            caught
            ",
        )?;
        assert_eq!(invalid_method, "SecurityError:true");
        Ok(())
    }
}
