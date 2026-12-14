//! WHATWG Fetch API: `Headers`, `Request`, `Response`, and `fetch()`.
//!
//! Spec: WHATWG Fetch §§2.2 (`Headers` list), 5.1 (`Headers` class), 5.2 (`Body`
//! mixin), 5.4 (`Request` class), 5.5 (`Response` class), and 5.6 (`fetch`
//! method). Network transport stays outside the VM behind [`FetchHost`], so the
//! realm owns Web IDL validation, header grammar checks, URL resolution,
//! `AbortSignal` cancellation, body consumption locks, and `Promise` settlement
//! while the embedder enforces partitioning and I/O budgets (SPEC.md §6).

use ae_gc::{ExternalTypeTag, Gc, GcError, GcScope};
use ae_url::Url as ParsedUrl;

use super::exec_run::fail_gc;
use super::{CallMode, Fail, Interp, PKey, Val, host};
use crate::cell::{
    JsCell, KIND_ARRAY_BUFFER, KIND_DATA_VIEW, KIND_ORDINARY, KIND_SHARED_ARRAY_BUFFER,
    KIND_TYPED_ARRAY, KIND_URL_SEARCH_PARAMS,
};
use crate::native::{
    DOM_CACHE_ROOT, SYM_ITERATOR, SYM_TO_STRING_TAG, URL_BASE_ROOT, apply_new_target,
    def_accessor_pair, def_gc, def_gc_key, make_fn,
};

type HeaderList = Vec<(String, String)>;

/// Request record passed from JavaScript `fetch()` to the embedder's [`FetchHost`].
///
/// Spec: WHATWG Fetch §2.2.5 (`request`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostFetchRequest {
    /// Resolved absolute URL.
    pub url: String,
    /// Normalized HTTP method token.
    pub method: String,
    /// Ordered `(lowercase_name, value)` header pairs.
    pub headers: HeaderList,
    /// Raw request body bytes.
    pub body: Vec<u8>,
    /// Request mode (`"cors"`, `"no-cors"`, `"same-origin"`, `"navigate"`).
    pub mode: String,
    /// Request credentials mode (`"same-origin"`, `"include"`, `"omit"`).
    pub credentials: String,
}

/// Response record returned by the embedder's [`FetchHost`].
///
/// Spec: WHATWG Fetch §2.2.6 (`response`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostFetchResponse {
    /// Final URL after any redirects.
    pub url: String,
    /// HTTP status code (`200..=599`).
    pub status: u16,
    /// HTTP status reason phrase.
    pub status_text: String,
    /// Ordered `(name, value)` response header pairs.
    pub headers: HeaderList,
    /// Decoded response body bytes.
    pub body: Vec<u8>,
    /// Whether the fetch traversed one or more redirects.
    pub redirected: bool,
}

/// Embedder transport backing `WindowOrWorkerGlobalScope.fetch()`.
///
/// Spec: WHATWG Fetch §4 (fetching) and SPEC.md §6 (partitioned networking).
pub trait FetchHost {
    /// Executes one network or fixture fetch; `Err` becomes a `TypeError`
    /// network rejection on the returned `Promise` (Fetch §4.1).
    fn fetch(&mut self, request: &HostFetchRequest) -> Result<HostFetchResponse, String>;
}

pub(crate) const N_HEADERS_CTOR: u32 = 3635;
pub(crate) const N_HEADERS_APPEND: u32 = 3636;
pub(crate) const N_HEADERS_DELETE: u32 = 3637;
pub(crate) const N_HEADERS_GET: u32 = 3638;
pub(crate) const N_HEADERS_GET_SET_COOKIE: u32 = 3639;
pub(crate) const N_HEADERS_HAS: u32 = 3640;
pub(crate) const N_HEADERS_SET: u32 = 3641;
pub(crate) const N_HEADERS_FOR_EACH: u32 = 3642;
pub(crate) const N_HEADERS_KEYS: u32 = 3643;
pub(crate) const N_HEADERS_VALUES: u32 = 3644;
pub(crate) const N_HEADERS_ENTRIES: u32 = 3645;

pub(crate) const N_REQUEST_CTOR: u32 = 3648;
pub(crate) const N_REQUEST_METHOD: u32 = 3649;
pub(crate) const N_REQUEST_URL: u32 = 3650;
pub(crate) const N_REQUEST_HEADERS: u32 = 3651;
pub(crate) const N_REQUEST_MODE: u32 = 3652;
pub(crate) const N_REQUEST_CREDENTIALS: u32 = 3653;
pub(crate) const N_REQUEST_CACHE: u32 = 3654;
pub(crate) const N_REQUEST_REDIRECT: u32 = 3655;
pub(crate) const N_REQUEST_REFERRER: u32 = 3656;
pub(crate) const N_REQUEST_INTEGRITY: u32 = 3657;
pub(crate) const N_REQUEST_DESTINATION: u32 = 3658;
pub(crate) const N_REQUEST_SIGNAL: u32 = 3659;
pub(crate) const N_REQUEST_CLONE: u32 = 3660;

pub(crate) const N_RESPONSE_CTOR: u32 = 3664;
pub(crate) const N_RESPONSE_ERROR_STATIC: u32 = 3665;
pub(crate) const N_RESPONSE_REDIRECT_STATIC: u32 = 3666;
pub(crate) const N_RESPONSE_JSON_STATIC: u32 = 3667;
pub(crate) const N_RESPONSE_TYPE: u32 = 3668;
pub(crate) const N_RESPONSE_URL: u32 = 3669;
pub(crate) const N_RESPONSE_REDIRECTED: u32 = 3670;
pub(crate) const N_RESPONSE_STATUS: u32 = 3671;
pub(crate) const N_RESPONSE_OK: u32 = 3672;
pub(crate) const N_RESPONSE_STATUS_TEXT: u32 = 3673;
pub(crate) const N_RESPONSE_HEADERS: u32 = 3674;
pub(crate) const N_RESPONSE_CLONE: u32 = 3675;

pub(crate) const N_BODY_USED: u32 = 3678;
pub(crate) const N_BODY_TEXT: u32 = 3679;
pub(crate) const N_BODY_JSON: u32 = 3680;
pub(crate) const N_BODY_ARRAY_BUFFER: u32 = 3681;
pub(crate) const N_BODY_BYTES: u32 = 3682;

pub(crate) const N_WINDOW_FETCH: u32 = 3685;

const BRAND_HEADERS: u32 = 0x4844_5253;
const BRAND_REQUEST: u32 = 0x5245_5155;
const BRAND_RESPONSE: u32 = 0x5245_5350;

const KEY_HEADERS_PROTO: &str = "\0fetchHeadersProto";
const KEY_REQUEST_PROTO: &str = "\0fetchRequestProto";
const KEY_RESPONSE_PROTO: &str = "\0fetchResponseProto";

/// Whether `id` belongs to `fetch_api`.
pub(crate) fn owns(id: u32) -> bool {
    (N_HEADERS_CTOR..=N_WINDOW_FETCH).contains(&id)
}

/// Dispatches `fetch_api` natives.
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
        N_HEADERS_CTOR => vm.headers_construct(arg(0), args.len(), new_target, construct),
        N_HEADERS_APPEND => vm.headers_append_or_set(this, arg(0), arg(1), args.len(), false),
        N_HEADERS_SET => vm.headers_append_or_set(this, arg(0), arg(1), args.len(), true),
        N_HEADERS_DELETE => vm.headers_delete(this, arg(0), args.len()),
        N_HEADERS_GET => vm.headers_get(this, arg(0), args.len()),
        N_HEADERS_GET_SET_COOKIE => vm.headers_get_set_cookie(this),
        N_HEADERS_HAS => vm.headers_has(this, arg(0), args.len()),
        N_HEADERS_FOR_EACH => vm.headers_for_each(this, arg(0), arg(1), args.len()),
        N_HEADERS_KEYS => vm.headers_iterator(this, 0),
        N_HEADERS_VALUES => vm.headers_iterator(this, 1),
        N_HEADERS_ENTRIES => vm.headers_iterator(this, 2),

        N_REQUEST_CTOR => vm.request_construct(arg(0), arg(1), args.len(), new_target, construct),
        N_REQUEST_METHOD => vm.fetch_obj_prop(this, BRAND_REQUEST, "\0method"),
        N_REQUEST_URL => vm.fetch_obj_prop(this, BRAND_REQUEST, "\0url"),
        N_REQUEST_HEADERS => vm.fetch_obj_prop(this, BRAND_REQUEST, "\0headers"),
        N_REQUEST_MODE => vm.fetch_obj_prop(this, BRAND_REQUEST, "\0mode"),
        N_REQUEST_CREDENTIALS => vm.fetch_obj_prop(this, BRAND_REQUEST, "\0credentials"),
        N_REQUEST_CACHE => vm.fetch_obj_prop(this, BRAND_REQUEST, "\0cache"),
        N_REQUEST_REDIRECT => vm.fetch_obj_prop(this, BRAND_REQUEST, "\0redirect"),
        N_REQUEST_REFERRER => vm.fetch_obj_prop(this, BRAND_REQUEST, "\0referrer"),
        N_REQUEST_INTEGRITY => vm.fetch_obj_prop(this, BRAND_REQUEST, "\0integrity"),
        N_REQUEST_DESTINATION => vm.fetch_obj_prop(this, BRAND_REQUEST, "\0destination"),
        N_REQUEST_SIGNAL => vm.fetch_obj_prop(this, BRAND_REQUEST, "\0signal"),
        N_REQUEST_CLONE => vm.request_clone(this),

        N_RESPONSE_CTOR => vm.response_construct(arg(0), arg(1), args.len(), new_target, construct),
        N_RESPONSE_ERROR_STATIC => vm.response_error_static(),
        N_RESPONSE_REDIRECT_STATIC => vm.response_redirect_static(arg(0), arg(1), args.len()),
        N_RESPONSE_JSON_STATIC => vm.response_json_static(arg(0), arg(1), args.len()),
        N_RESPONSE_TYPE => vm.fetch_obj_prop(this, BRAND_RESPONSE, "\0type"),
        N_RESPONSE_URL => vm.fetch_obj_prop(this, BRAND_RESPONSE, "\0url"),
        N_RESPONSE_REDIRECTED => vm.fetch_obj_prop(this, BRAND_RESPONSE, "\0redirected"),
        N_RESPONSE_STATUS => vm.fetch_obj_prop(this, BRAND_RESPONSE, "\0status"),
        N_RESPONSE_OK => {
            let value = vm.fetch_obj_prop(this, BRAND_RESPONSE, "\0status")?;
            let status = vm.to_number(value)?;
            Ok(Val::bool((200.0..=299.0).contains(&status)))
        }
        N_RESPONSE_STATUS_TEXT => vm.fetch_obj_prop(this, BRAND_RESPONSE, "\0statusText"),
        N_RESPONSE_HEADERS => vm.fetch_obj_prop(this, BRAND_RESPONSE, "\0headers"),
        N_RESPONSE_CLONE => vm.response_clone(this),

        N_BODY_USED => vm.body_used_getter(this),
        N_BODY_TEXT => vm.body_consume_promise(this, BodyFormat::Text),
        N_BODY_JSON => vm.body_consume_promise(this, BodyFormat::Json),
        N_BODY_ARRAY_BUFFER => vm.body_consume_promise(this, BodyFormat::ArrayBuffer),
        N_BODY_BYTES => vm.body_consume_promise(this, BodyFormat::Bytes),

        N_WINDOW_FETCH => vm.window_fetch(arg(0), arg(1), args.len()),
        _ => Err(host(format!("unknown fetch_api native {id}"))),
    }
}

#[derive(Clone, Copy)]
enum BodyFormat {
    Text,
    Json,
    ArrayBuffer,
    Bytes,
}

fn proto_with_tag<'gc>(
    scope: &mut GcScope<'gc>,
    object_proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    tag_name: &str,
) -> Result<Gc<'gc, JsCell>, GcError> {
    let proto = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_ORDINARY);
        cell.proto = token.field(object_proto);
        cell
    })?;
    let tag = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(crate::cell::KIND_STRING);
        cell.extensible = false;
        tag_name.clone_into(&mut cell.text);
        cell.proto = token.field(string_proto);
        cell
    })?;
    def_gc_key(
        scope,
        proto,
        crate::cell::Key::Sym(SYM_TO_STRING_TAG),
        tag,
        false,
        false,
        true,
    )?;
    Ok(proto)
}

fn install_body_mixin<'gc>(
    scope: &mut GcScope<'gc>,
    proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
) -> Result<(), GcError> {
    let used_get = make_fn(scope, "get bodyUsed", 0, N_BODY_USED, function_proto, false)?;
    def_accessor_pair(scope, proto, "bodyUsed", Some(used_get), None)?;
    for (name, id) in [
        ("text", N_BODY_TEXT),
        ("json", N_BODY_JSON),
        ("arrayBuffer", N_BODY_ARRAY_BUFFER),
        ("bytes", N_BODY_BYTES),
    ] {
        let f = make_fn(scope, name, 0, id, function_proto, false)?;
        def_gc(scope, proto, name, f, true, true, true)?;
    }
    Ok(())
}

/// Installs `Headers`, `Request`, `Response`, and `fetch` onto `global` and `cache`.
pub(crate) fn install<'gc>(
    scope: &mut GcScope<'gc>,
    global: Gc<'gc, JsCell>,
    cache: Gc<'gc, JsCell>,
    object_proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
) -> Result<(), GcError> {
    // 1. Headers
    let headers_proto = proto_with_tag(scope, object_proto, string_proto, "Headers")?;
    for (name, len, id) in [
        ("append", 2, N_HEADERS_APPEND),
        ("delete", 1, N_HEADERS_DELETE),
        ("get", 1, N_HEADERS_GET),
        ("getSetCookie", 0, N_HEADERS_GET_SET_COOKIE),
        ("has", 1, N_HEADERS_HAS),
        ("set", 2, N_HEADERS_SET),
        ("forEach", 1, N_HEADERS_FOR_EACH),
        ("keys", 0, N_HEADERS_KEYS),
        ("values", 0, N_HEADERS_VALUES),
    ] {
        let f = make_fn(scope, name, len, id, function_proto, false)?;
        def_gc(scope, headers_proto, name, f, true, true, true)?;
    }
    let entries_fn = make_fn(
        scope,
        "entries",
        0,
        N_HEADERS_ENTRIES,
        function_proto,
        false,
    )?;
    def_gc(
        scope,
        headers_proto,
        "entries",
        entries_fn,
        true,
        true,
        true,
    )?;
    def_gc_key(
        scope,
        headers_proto,
        crate::cell::Key::Sym(SYM_ITERATOR),
        entries_fn,
        true,
        false,
        true,
    )?;
    let headers_ctor = make_fn(scope, "Headers", 0, N_HEADERS_CTOR, function_proto, true)?;
    def_gc(
        scope,
        headers_ctor,
        "prototype",
        headers_proto,
        false,
        false,
        false,
    )?;
    def_gc(
        scope,
        headers_proto,
        "constructor",
        headers_ctor,
        true,
        false,
        true,
    )?;
    def_gc(scope, global, "Headers", headers_ctor, true, false, true)?;
    def_gc(
        scope,
        cache,
        KEY_HEADERS_PROTO,
        headers_proto,
        false,
        false,
        false,
    )?;

    // 2. Request
    let request_proto = proto_with_tag(scope, object_proto, string_proto, "Request")?;
    for (name, id) in [
        ("method", N_REQUEST_METHOD),
        ("url", N_REQUEST_URL),
        ("headers", N_REQUEST_HEADERS),
        ("mode", N_REQUEST_MODE),
        ("credentials", N_REQUEST_CREDENTIALS),
        ("cache", N_REQUEST_CACHE),
        ("redirect", N_REQUEST_REDIRECT),
        ("referrer", N_REQUEST_REFERRER),
        ("integrity", N_REQUEST_INTEGRITY),
        ("destination", N_REQUEST_DESTINATION),
        ("signal", N_REQUEST_SIGNAL),
    ] {
        let getter = make_fn(scope, &format!("get {name}"), 0, id, function_proto, false)?;
        def_accessor_pair(scope, request_proto, name, Some(getter), None)?;
    }
    let req_clone = make_fn(scope, "clone", 0, N_REQUEST_CLONE, function_proto, false)?;
    def_gc(scope, request_proto, "clone", req_clone, true, true, true)?;
    install_body_mixin(scope, request_proto, function_proto)?;
    let request_ctor = make_fn(scope, "Request", 1, N_REQUEST_CTOR, function_proto, true)?;
    def_gc(
        scope,
        request_ctor,
        "prototype",
        request_proto,
        false,
        false,
        false,
    )?;
    def_gc(
        scope,
        request_proto,
        "constructor",
        request_ctor,
        true,
        false,
        true,
    )?;
    def_gc(scope, global, "Request", request_ctor, true, false, true)?;
    def_gc(
        scope,
        cache,
        KEY_REQUEST_PROTO,
        request_proto,
        false,
        false,
        false,
    )?;

    // 3. Response
    let response_proto = proto_with_tag(scope, object_proto, string_proto, "Response")?;
    for (name, id) in [
        ("type", N_RESPONSE_TYPE),
        ("url", N_RESPONSE_URL),
        ("redirected", N_RESPONSE_REDIRECTED),
        ("status", N_RESPONSE_STATUS),
        ("ok", N_RESPONSE_OK),
        ("statusText", N_RESPONSE_STATUS_TEXT),
        ("headers", N_RESPONSE_HEADERS),
    ] {
        let getter = make_fn(scope, &format!("get {name}"), 0, id, function_proto, false)?;
        def_accessor_pair(scope, response_proto, name, Some(getter), None)?;
    }
    let res_clone = make_fn(scope, "clone", 0, N_RESPONSE_CLONE, function_proto, false)?;
    def_gc(scope, response_proto, "clone", res_clone, true, true, true)?;
    install_body_mixin(scope, response_proto, function_proto)?;
    let response_ctor = make_fn(scope, "Response", 0, N_RESPONSE_CTOR, function_proto, true)?;
    def_gc(
        scope,
        response_ctor,
        "prototype",
        response_proto,
        false,
        false,
        false,
    )?;
    def_gc(
        scope,
        response_proto,
        "constructor",
        response_ctor,
        true,
        false,
        true,
    )?;
    for (name, len, id) in [
        ("error", 0, N_RESPONSE_ERROR_STATIC),
        ("redirect", 1, N_RESPONSE_REDIRECT_STATIC),
        ("json", 1, N_RESPONSE_JSON_STATIC),
    ] {
        let f = make_fn(scope, name, len, id, function_proto, false)?;
        def_gc(scope, response_ctor, name, f, true, true, true)?;
    }
    def_gc(scope, global, "Response", response_ctor, true, false, true)?;
    def_gc(
        scope,
        cache,
        KEY_RESPONSE_PROTO,
        response_proto,
        false,
        false,
        false,
    )?;

    // 4. global fetch()
    let fetch_fn = make_fn(scope, "fetch", 1, N_WINDOW_FETCH, function_proto, false)?;
    def_gc(scope, global, "fetch", fetch_fn, true, true, true)?;
    Ok(())
}

/// RFC 9110 §5.6.2 HTTP token characters.
fn is_valid_header_name(name: &str) -> bool {
    !name.is_empty()
        && name.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(
                    b,
                    b'!' | b'#'
                        | b'$'
                        | b'%'
                        | b'&'
                        | b'\''
                        | b'*'
                        | b'+'
                        | b'-'
                        | b'.'
                        | b'^'
                        | b'_'
                        | b'`'
                        | b'|'
                        | b'~'
                )
        })
}

/// WHATWG Fetch §2.2.2 header value normalization and validation.
fn normalize_header_value(raw: &str) -> Option<String> {
    let trimmed = raw.trim_matches(|c| matches!(c, ' ' | '\t' | '\r' | '\n'));
    if trimmed
        .chars()
        .any(|c| c == '\0' || c == '\r' || c == '\n' || (c as u32) > 0xFF)
    {
        return None;
    }
    Some(trimmed.to_owned())
}

/// WHATWG Fetch §2.2.1 method normalization and forbidden-method check.
fn normalize_method(raw: &str) -> Option<String> {
    if !is_valid_header_name(raw) {
        return None;
    }
    if raw.eq_ignore_ascii_case("CONNECT")
        || raw.eq_ignore_ascii_case("TRACE")
        || raw.eq_ignore_ascii_case("TRACK")
    {
        return None;
    }
    for std_m in ["DELETE", "GET", "HEAD", "OPTIONS", "POST", "PUT"] {
        if raw.eq_ignore_ascii_case(std_m) {
            return Some(std_m.to_owned());
        }
    }
    Some(raw.to_owned())
}

impl<'gc> Interp<'gc> {
    fn fetch_cache(&mut self) -> Result<Val<'gc>, Fail<'gc>> {
        let root = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_CACHE_ROOT)
            .map_err(fail_gc)?;
        Ok(Val::from_cell(root))
    }

    fn fetch_proto(&mut self, key: &str) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let cache = self.fetch_cache()?;
        let v = self.get_str(cache, key)?;
        v.cell
            .ok_or_else(|| host(format!("missing fetch prototype {key}")))
    }

    fn fetch_branded_cell(
        &mut self,
        this: Val<'gc>,
        brand: u32,
    ) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.scope.get(cell).map_err(fail_gc)?.primitive_id != brand {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(cell)
    }

    fn fetch_obj_prop(
        &mut self,
        this: Val<'gc>,
        brand: u32,
        key: &str,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.fetch_branded_cell(this, brand)?;
        self.get_str(Val::from_cell(cell), key)
    }

    fn resolve_fetch_url(&mut self, raw: &str) -> Result<String, Fail<'gc>> {
        let base_cell = self
            .scope
            .handle_from_named_root::<JsCell>(URL_BASE_ROOT)
            .map_err(fail_gc)?;
        let base_text = self.scope.get(base_cell).map_err(fail_gc)?.text.clone();
        let base_parsed = if base_text.is_empty() {
            None
        } else {
            ParsedUrl::parse(&base_text).ok()
        };
        ParsedUrl::parse_with_base(raw, base_parsed.as_ref())
            .map(|u| u.href())
            .map_err(|_| self.type_error(&format!("Failed to parse URL from {raw}")))
    }

    // --- Headers ---

    fn alloc_headers_from_pairs(
        &mut self,
        pairs: &[(String, String)],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let proto = self.fetch_proto(KEY_HEADERS_PROTO)?;
        let cell = self.alloc_with(|token| {
            let mut c = JsCell::blank(KIND_ORDINARY);
            c.proto = token.field(proto);
            c.primitive_id = BRAND_HEADERS;
            c
        })?;
        let val = Val::from_cell(cell);
        self.headers_store_pairs(cell, pairs)?;
        Ok(val)
    }

    fn headers_load_pairs(&mut self, cell: Gc<'gc, JsCell>) -> Result<HeaderList, Fail<'gc>> {
        let keys = self.scope.get(cell).map_err(fail_gc)?.keys.clone();
        let mut out = Vec::with_capacity(keys.len() / 2);
        let mut idx = 0usize;
        while idx + 1 < keys.len() {
            out.push((keys[idx].clone(), keys[idx + 1].clone()));
            idx += 2;
        }
        Ok(out)
    }

    fn headers_store_pairs(
        &mut self,
        cell: Gc<'gc, JsCell>,
        pairs: &[(String, String)],
    ) -> Result<(), Fail<'gc>> {
        let mut flat = Vec::with_capacity(pairs.len() * 2);
        for (k, v) in pairs {
            flat.push(k.clone());
            flat.push(v.clone());
        }
        self.scope
            .mutate_cell(cell, |c, _| c.keys = flat)
            .map_err(fail_gc)
    }

    fn headers_fill(&mut self, cell: Gc<'gc, JsCell>, init: Val<'gc>) -> Result<(), Fail<'gc>> {
        if let Some(init_cell) = init.cell
            && self.scope.get(init_cell).map_err(fail_gc)?.primitive_id == BRAND_HEADERS
        {
            let pairs = self.headers_load_pairs(init_cell)?;
            for (k, v) in pairs {
                self.headers_append_raw(cell, &k, &v)?;
            }
            return Ok(());
        }
        if !self.is_object(init)? {
            return Err(self.type_error("Headers init must be an object or sequence"));
        }
        let iter_fn = self.get(init, PKey::Sym(SYM_ITERATOR), init)?;
        if !self.is_nullish(iter_fn) {
            let iter = self.get_iterator(init)?;
            let next = self.iter_next_method(iter)?;
            while let Some(step) = self.iter_step_with(iter, next)? {
                if !self.is_object(step)? {
                    return Err(self.type_error("Headers sequence entry must be an object"));
                }
                let len = self.length_of_array_like(step)?;
                if len != 2.0 {
                    return Err(self.type_error("Headers sequence entry must have length 2"));
                }
                let value = self.get_index(step, 0)?;
                let k = self.to_string(value)?;
                let value = self.get_index(step, 1)?;
                let v = self.to_string(value)?;
                self.headers_append_raw(cell, &k, &v)?;
            }
            return Ok(());
        }
        for key in self.own_keys(init, true)? {
            let v = self.get(init, PKey::Str(key.clone()), init)?;
            let vs = self.to_string(v)?;
            self.headers_append_raw(cell, &key, &vs)?;
        }
        Ok(())
    }

    fn headers_append_raw(
        &mut self,
        cell: Gc<'gc, JsCell>,
        name: &str,
        value: &str,
    ) -> Result<(), Fail<'gc>> {
        if !is_valid_header_name(name) {
            return Err(self.type_error(&format!("Invalid header name: '{name}'")));
        }
        let Some(norm_val) = normalize_header_value(value) else {
            return Err(self.type_error("Invalid header value"));
        };
        let mut pairs = self.headers_load_pairs(cell)?;
        pairs.push((name.to_ascii_lowercase(), norm_val));
        self.headers_store_pairs(cell, &pairs)
    }

    fn headers_construct(
        &mut self,
        init: Val<'gc>,
        arg_count: usize,
        new_target: Val<'gc>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !construct {
            return Err(self.type_error("Constructor Headers requires 'new'"));
        }
        let val = self.alloc_headers_from_pairs(&[])?;
        let Some(cell) = val.cell else {
            return Err(host("Headers cell missing"));
        };
        if arg_count > 0 && !self.is_undefined(init) {
            self.headers_fill(cell, init)?;
        }
        apply_new_target(self, val, new_target)
    }

    fn headers_append_or_set(
        &mut self,
        this: Val<'gc>,
        name_arg: Val<'gc>,
        value_arg: Val<'gc>,
        arg_count: usize,
        replace: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.fetch_branded_cell(this, BRAND_HEADERS)?;
        if arg_count < 2 {
            return Err(self.type_error(&format!(
                "2 arguments required, but only {arg_count} present"
            )));
        }
        let name = self.to_string(name_arg)?;
        let value = self.to_string(value_arg)?;
        if !is_valid_header_name(&name) {
            return Err(self.type_error(&format!("Invalid header name: '{name}'")));
        }
        let Some(norm_val) = normalize_header_value(&value) else {
            return Err(self.type_error("Invalid header value"));
        };
        let lower = name.to_ascii_lowercase();
        let mut pairs = self.headers_load_pairs(cell)?;
        if replace {
            let mut updated = false;
            let mut next = Vec::with_capacity(pairs.len() + 1);
            for (k, v) in pairs {
                if k == lower {
                    if !updated {
                        next.push((lower.clone(), norm_val.clone()));
                        updated = true;
                    }
                } else {
                    next.push((k, v));
                }
            }
            if !updated {
                next.push((lower, norm_val));
            }
            pairs = next;
        } else {
            pairs.push((lower, norm_val));
        }
        self.headers_store_pairs(cell, &pairs)?;
        Ok(Val::undef())
    }

    fn headers_delete(
        &mut self,
        this: Val<'gc>,
        name_arg: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.fetch_branded_cell(this, BRAND_HEADERS)?;
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        let name = self.to_string(name_arg)?;
        if !is_valid_header_name(&name) {
            return Err(self.type_error(&format!("Invalid header name: '{name}'")));
        }
        let lower = name.to_ascii_lowercase();
        let mut pairs = self.headers_load_pairs(cell)?;
        pairs.retain(|(k, _)| k != &lower);
        self.headers_store_pairs(cell, &pairs)?;
        Ok(Val::undef())
    }

    fn headers_get(
        &mut self,
        this: Val<'gc>,
        name_arg: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.fetch_branded_cell(this, BRAND_HEADERS)?;
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        let name = self.to_string(name_arg)?;
        if !is_valid_header_name(&name) {
            return Err(self.type_error(&format!("Invalid header name: '{name}'")));
        }
        let lower = name.to_ascii_lowercase();
        let pairs = self.headers_load_pairs(cell)?;
        let vals: Vec<&str> = pairs
            .iter()
            .filter(|(k, _)| k == &lower)
            .map(|(_, v)| v.as_str())
            .collect();
        if vals.is_empty() {
            Ok(Val::null())
        } else {
            self.new_string(&vals.join(", "))
        }
    }

    fn headers_get_set_cookie(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.fetch_branded_cell(this, BRAND_HEADERS)?;
        let pairs = self.headers_load_pairs(cell)?;
        let arr = self.new_array()?;
        let mut idx = 0usize;
        for (k, v) in pairs {
            if k == "set-cookie" {
                let sv = self.new_string(&v)?;
                self.set_str(arr, &idx.to_string(), sv, true)?;
                idx += 1;
            }
        }
        Ok(arr)
    }

    fn headers_has(
        &mut self,
        this: Val<'gc>,
        name_arg: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.fetch_branded_cell(this, BRAND_HEADERS)?;
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        let name = self.to_string(name_arg)?;
        if !is_valid_header_name(&name) {
            return Err(self.type_error(&format!("Invalid header name: '{name}'")));
        }
        let lower = name.to_ascii_lowercase();
        let pairs = self.headers_load_pairs(cell)?;
        Ok(Val::bool(pairs.iter().any(|(k, _)| k == &lower)))
    }

    /// Sorted combined list per WHATWG Fetch §2.2.2 ("sort and combine").
    fn headers_sorted_combined(&mut self, cell: Gc<'gc, JsCell>) -> Result<HeaderList, Fail<'gc>> {
        let pairs = self.headers_load_pairs(cell)?;
        let mut out: HeaderList = Vec::new();
        let mut sorted = pairs;
        sorted.sort_by(|a, b| a.0.cmp(&b.0));
        for (k, v) in sorted {
            if k == "set-cookie" {
                out.push((k, v));
            } else if let Some(last) = out.last_mut().filter(|(lk, _)| *lk == k) {
                last.1.push_str(", ");
                last.1.push_str(&v);
            } else {
                out.push((k, v));
            }
        }
        Ok(out)
    }

    fn headers_for_each(
        &mut self,
        this: Val<'gc>,
        callback: Val<'gc>,
        this_arg: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.fetch_branded_cell(this, BRAND_HEADERS)?;
        if arg_count == 0 || !self.is_callable(callback)? {
            return Err(self.type_error("Headers.forEach callback must be a function"));
        }
        let items = self.headers_sorted_combined(cell)?;
        for (k, v) in items {
            let vv = self.new_string(&v)?;
            let kv = self.new_string(&k)?;
            self.call_value(callback, this_arg, &[vv, kv, this], CallMode::Call)?;
        }
        Ok(Val::undef())
    }

    fn headers_iterator(&mut self, this: Val<'gc>, mode: u8) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.fetch_branded_cell(this, BRAND_HEADERS)?;
        let items = self.headers_sorted_combined(cell)?;
        let arr = self.new_array()?;
        for (idx, (k, v)) in items.into_iter().enumerate() {
            let item = match mode {
                0 => self.new_string(&k)?,
                1 => self.new_string(&v)?,
                _ => {
                    let pair = self.new_array()?;
                    let kv = self.new_string(&k)?;
                    let vv = self.new_string(&v)?;
                    self.set_str(pair, "0", kv, true)?;
                    self.set_str(pair, "1", vv, true)?;
                    pair
                }
            };
            self.set_str(arr, &idx.to_string(), item, true)?;
        }
        self.make_iterator(arr)
    }

    // --- Body extraction & consumption (WHATWG Fetch §5.2) ---

    fn extract_body_init(
        &mut self,
        body: Val<'gc>,
    ) -> Result<(Vec<u8>, Option<&'static str>), Fail<'gc>> {
        if let Some(cell) = body.cell {
            let kind = self.kind(cell)?;
            if matches!(
                kind,
                KIND_ARRAY_BUFFER | KIND_SHARED_ARRAY_BUFFER | KIND_TYPED_ARRAY | KIND_DATA_VIEW
            ) {
                return Ok((self.text_codec_buffer_source(body)?, None));
            }
            if kind == KIND_URL_SEARCH_PARAMS {
                let text = self.scope.get(cell).map_err(fail_gc)?.text.clone();
                return Ok((
                    text.into_bytes(),
                    Some("application/x-www-form-urlencoded;charset=UTF-8"),
                ));
            }
        }
        let text = self.to_string(body)?;
        Ok((text.into_bytes(), Some("text/plain;charset=UTF-8")))
    }

    fn attach_body_bytes(
        &mut self,
        cell: Gc<'gc, JsCell>,
        bytes: Option<Vec<u8>>,
    ) -> Result<(), Fail<'gc>> {
        match bytes {
            Some(vec) => {
                let u8_arr = self.text_codec_new_uint8_array(vec)?;
                self.def_val(
                    cell,
                    &PKey::Str("\0body".to_owned()),
                    u8_arr,
                    true,
                    false,
                    true,
                )?;
                self.def_val(
                    cell,
                    &PKey::Str("\0hasBody".to_owned()),
                    Val::bool(true),
                    true,
                    false,
                    true,
                )?;
            }
            None => {
                self.def_val(
                    cell,
                    &PKey::Str("\0body".to_owned()),
                    Val::null(),
                    true,
                    false,
                    true,
                )?;
                self.def_val(
                    cell,
                    &PKey::Str("\0hasBody".to_owned()),
                    Val::bool(false),
                    true,
                    false,
                    true,
                )?;
            }
        }
        self.def_val(
            cell,
            &PKey::Str("\0bodyUsed".to_owned()),
            Val::bool(false),
            true,
            false,
            true,
        )
    }

    fn read_stored_body(&mut self, obj: Val<'gc>) -> Result<Option<Vec<u8>>, Fail<'gc>> {
        let value = self.get_str(obj, "\0hasBody")?;
        let has = self.as_bool(value) == Some(true);
        if !has {
            return Ok(None);
        }
        let b = self.get_str(obj, "\0body")?;
        if self.is_nullish(b) {
            Ok(Some(Vec::new()))
        } else {
            Ok(Some(self.text_codec_buffer_source(b)?))
        }
    }

    fn body_receiver_cell(&mut self, this: Val<'gc>) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        let brand = self.scope.get(cell).map_err(fail_gc)?.primitive_id;
        if brand != BRAND_REQUEST && brand != BRAND_RESPONSE {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(cell)
    }

    fn body_used_getter(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.body_receiver_cell(this)?;
        let value = self.get_str(Val::from_cell(cell), "\0bodyUsed")?;
        let used = self.as_bool(value) == Some(true);
        Ok(Val::bool(used))
    }

    fn body_consume_promise(
        &mut self,
        this: Val<'gc>,
        format: BodyFormat,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let promise = self.new_async_promise()?;
        let Some(cell) = this.cell else {
            let err = self.make_type_error_val("Illegal invocation")?;
            self.async_reject_result(promise, err)?;
            return Ok(Val::from_cell(promise));
        };
        let brand = self.scope.get(cell).map_err(fail_gc)?.primitive_id;
        if brand != BRAND_REQUEST && brand != BRAND_RESPONSE {
            let err = self.make_type_error_val("Illegal invocation")?;
            self.async_reject_result(promise, err)?;
            return Ok(Val::from_cell(promise));
        }
        let obj = Val::from_cell(cell);
        let value = self.get_str(obj, "\0bodyUsed")?;
        if self.as_bool(value) == Some(true) {
            let err = self.make_type_error_val("Body stream already read")?;
            self.async_reject_result(promise, err)?;
            return Ok(Val::from_cell(promise));
        }
        let value = self.get_str(obj, "\0hasBody")?;
        if self.as_bool(value) == Some(true) {
            self.set_str(obj, "\0bodyUsed", Val::bool(true), true)?;
        }
        let bytes = self.read_stored_body(obj)?.unwrap_or_default();
        let outcome = match format {
            BodyFormat::Text => {
                let text = String::from_utf8_lossy(&bytes);
                self.new_string(&text)
            }
            BodyFormat::Json => {
                let text = String::from_utf8_lossy(&bytes);
                crate::native::parse_json_value(self, &text)
            }
            BodyFormat::Bytes => self.text_codec_new_uint8_array(bytes),
            BodyFormat::ArrayBuffer => self.alloc_array_buffer(bytes),
        };
        match outcome {
            Ok(val) => self.async_resolve_result(promise, val)?,
            Err(Fail::Throw(reason)) => self.async_reject_result(promise, reason)?,
            Err(fail) => return Err(fail),
        }
        Ok(Val::from_cell(promise))
    }

    fn alloc_array_buffer(&mut self, bytes: Vec<u8>) -> Result<Val<'gc>, Fail<'gc>> {
        let len = bytes.len();
        let handle = self
            .scope
            .insert_external(ExternalTypeTag::BACKING_STORE, bytes)
            .map_err(fail_gc)?;
        let proto = self.array_buffer_proto;
        let buffer = match self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_ARRAY_BUFFER);
            cell.proto = token.field(proto);
            cell.primitive_id = handle.raw();
            cell.length = len as f64;
            cell
        }) {
            Ok(cell) => cell,
            Err(fail) => {
                let _ = self
                    .scope
                    .remove_external::<Vec<u8>>(handle, ExternalTypeTag::BACKING_STORE);
                return Err(fail);
            }
        };
        self.scope.finalization_register(
            self.buffer_registry,
            buffer.erase(),
            u64::from(handle.raw()),
            None,
            Some(u64::from(handle.raw())),
        );
        Ok(Val::from_cell(buffer))
    }

    fn make_type_error_val(&mut self, message: &str) -> Result<Val<'gc>, Fail<'gc>> {
        match self.type_error(message) {
            Fail::Throw(v) => Ok(v),
            Fail::Host(m) => Err(host(m)),
        }
    }

    // --- Request (WHATWG Fetch §5.4) ---

    fn request_build(
        &mut self,
        input: Val<'gc>,
        init: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        let mut method = "GET".to_owned();
        let url: String;
        let mut header_pairs: HeaderList = Vec::new();
        let mut mode = "cors".to_owned();
        let mut credentials = "same-origin".to_owned();
        let mut cache_mode = "default".to_owned();
        let mut redirect = "follow".to_owned();
        let mut referrer = "about:client".to_owned();
        let mut integrity = String::new();
        let mut signal = Val::undef();
        let mut body_bytes: Option<Vec<u8>> = None;

        if let Some(in_cell) = input.cell
            && self.scope.get(in_cell).map_err(fail_gc)?.primitive_id == BRAND_REQUEST
        {
            let req_obj = Val::from_cell(in_cell);
            let value = self.get_str(req_obj, "\0bodyUsed")?;
            if self.as_bool(value) == Some(true)
                && (arg_count < 2 || self.is_nullish(init) || {
                    let body = self.get_str(init, "body")?;
                    self.is_nullish(body)
                })
            {
                return Err(self.type_error("Cannot construct Request from a disturbed Request"));
            }
            url = self.string_property(req_obj, "\0url")?;
            method = self.string_property(req_obj, "\0method")?;
            mode = self.string_property(req_obj, "\0mode")?;
            credentials = self.string_property(req_obj, "\0credentials")?;
            cache_mode = self.string_property(req_obj, "\0cache")?;
            redirect = self.string_property(req_obj, "\0redirect")?;
            referrer = self.string_property(req_obj, "\0referrer")?;
            integrity = self.string_property(req_obj, "\0integrity")?;
            signal = self.get_str(req_obj, "\0signal")?;
            if let Some(hc) = self.get_str(req_obj, "\0headers")?.cell {
                header_pairs = self.headers_load_pairs(hc)?;
            }
            body_bytes = self.read_stored_body(req_obj)?;
            if body_bytes.is_some() {
                self.set_str(req_obj, "\0bodyUsed", Val::bool(true), true)?;
            }
        } else {
            let raw_url = self.to_string(input)?;
            url = self.resolve_fetch_url(&raw_url)?;
        }

        if arg_count >= 2 && !self.is_nullish(init) {
            if !self.is_object(init)? {
                return Err(self.type_error("RequestInit must be an object"));
            }
            let mv = self.get_str(init, "method")?;
            if !self.is_undefined(mv) {
                let raw_m = self.to_string(mv)?;
                method = normalize_method(&raw_m)
                    .ok_or_else(|| self.type_error(&format!("Invalid request method '{raw_m}'")))?;
            }
            let hv = self.get_str(init, "headers")?;
            if !self.is_undefined(hv) {
                let h_obj = self.alloc_headers_from_pairs(&[])?;
                if let Some(hc) = h_obj.cell {
                    self.headers_fill(hc, hv)?;
                    header_pairs = self.headers_load_pairs(hc)?;
                }
            }
            for (prop, target, allowed) in [
                (
                    "mode",
                    &mut mode,
                    &["cors", "no-cors", "same-origin", "navigate"][..],
                ),
                (
                    "credentials",
                    &mut credentials,
                    &["omit", "same-origin", "include"][..],
                ),
                (
                    "cache",
                    &mut cache_mode,
                    &[
                        "default",
                        "no-store",
                        "reload",
                        "no-cache",
                        "force-cache",
                        "only-if-cached",
                    ][..],
                ),
                (
                    "redirect",
                    &mut redirect,
                    &["follow", "error", "manual"][..],
                ),
            ] {
                let pv = self.get_str(init, prop)?;
                if !self.is_undefined(pv) {
                    let s = self.to_string(pv)?;
                    if !allowed.contains(&s.as_str()) {
                        return Err(self.type_error(&format!("Invalid RequestInit.{prop} '{s}'")));
                    }
                    *target = s;
                }
            }
            let ref_v = self.get_str(init, "referrer")?;
            if !self.is_undefined(ref_v) {
                referrer = self.to_string(ref_v)?;
            }
            let int_v = self.get_str(init, "integrity")?;
            if !self.is_undefined(int_v) {
                integrity = self.to_string(int_v)?;
            }
            let sig_v = self.get_str(init, "signal")?;
            if !self.is_nullish(sig_v) {
                // Verify AbortSignal brand via `abort_value_aborted`.
                let _ = self.abort_value_aborted(sig_v)?;
                signal = sig_v;
            }
            let bv = self.get_str(init, "body")?;
            if !self.is_nullish(bv) {
                let (extracted, default_ct) = self.extract_body_init(bv)?;
                body_bytes = Some(extracted);
                if let Some(ct) = default_ct
                    && !header_pairs.iter().any(|(k, _)| k == "content-type")
                {
                    header_pairs.push(("content-type".to_owned(), ct.to_owned()));
                }
            } else if self.is_null(bv) {
                body_bytes = None;
            }
        }

        if matches!(method.as_str(), "GET" | "HEAD") && body_bytes.is_some() {
            return Err(self.type_error("Request with GET/HEAD method cannot have body"));
        }

        if self.is_undefined(signal) {
            signal = self.new_default_abort_signal()?;
        }

        let headers_obj = self.alloc_headers_from_pairs(&header_pairs)?;
        let proto = self.fetch_proto(KEY_REQUEST_PROTO)?;
        let cell = self.alloc_with(|token| {
            let mut c = JsCell::blank(KIND_ORDINARY);
            c.proto = token.field(proto);
            c.primitive_id = BRAND_REQUEST;
            c
        })?;
        for (k, s) in [
            ("\0method", method.as_str()),
            ("\0url", url.as_str()),
            ("\0mode", mode.as_str()),
            ("\0credentials", credentials.as_str()),
            ("\0cache", cache_mode.as_str()),
            ("\0redirect", redirect.as_str()),
            ("\0referrer", referrer.as_str()),
            ("\0integrity", integrity.as_str()),
            ("\0destination", ""),
        ] {
            let sv = self.new_string(s)?;
            self.def_val(cell, &PKey::Str(k.to_owned()), sv, true, false, true)?;
        }
        self.def_val(
            cell,
            &PKey::Str("\0headers".to_owned()),
            headers_obj,
            false,
            false,
            true,
        )?;
        self.def_val(
            cell,
            &PKey::Str("\0signal".to_owned()),
            signal,
            false,
            false,
            true,
        )?;
        self.attach_body_bytes(cell, body_bytes)?;
        Ok(Val::from_cell(cell))
    }

    fn new_default_abort_signal(&mut self) -> Result<Val<'gc>, Fail<'gc>> {
        let win = self.window_object()?;
        let ctor = self.get_str(win, "AbortController")?;
        if self.is_callable(ctor)? {
            let ctrl = self.abort_controller_constructor(ctor, ctor, true)?;
            return self.get_str(ctrl, "signal");
        }
        Ok(Val::null())
    }

    fn request_construct(
        &mut self,
        input: Val<'gc>,
        init: Val<'gc>,
        arg_count: usize,
        new_target: Val<'gc>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !construct {
            return Err(self.type_error("Constructor Request requires 'new'"));
        }
        let req = self.request_build(input, init, arg_count)?;
        apply_new_target(self, req, new_target)
    }

    fn request_clone(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.fetch_branded_cell(this, BRAND_REQUEST)?;
        let obj = Val::from_cell(cell);
        let value = self.get_str(obj, "\0bodyUsed")?;
        if self.as_bool(value) == Some(true) {
            return Err(self.type_error("Cannot clone a Request whose body is already used"));
        }
        let proto = self.fetch_proto(KEY_REQUEST_PROTO)?;
        let cloned = self.alloc_with(|token| {
            let mut c = JsCell::blank(KIND_ORDINARY);
            c.proto = token.field(proto);
            c.primitive_id = BRAND_REQUEST;
            c
        })?;
        for k in [
            "\0method",
            "\0url",
            "\0mode",
            "\0credentials",
            "\0cache",
            "\0redirect",
            "\0referrer",
            "\0integrity",
            "\0destination",
            "\0signal",
        ] {
            let v = self.get_str(obj, k)?;
            self.def_val(cloned, &PKey::Str(k.to_owned()), v, true, false, true)?;
        }
        let pairs = if let Some(hc) = self.get_str(obj, "\0headers")?.cell {
            self.headers_load_pairs(hc)?
        } else {
            Vec::new()
        };
        let headers_copy = self.alloc_headers_from_pairs(&pairs)?;
        self.def_val(
            cloned,
            &PKey::Str("\0headers".to_owned()),
            headers_copy,
            false,
            false,
            true,
        )?;
        let body = self.read_stored_body(obj)?;
        self.attach_body_bytes(cloned, body)?;
        Ok(Val::from_cell(cloned))
    }

    // --- Response (WHATWG Fetch §5.5) ---

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn alloc_response_object(
        &mut self,
        resp_type: &str,
        url: &str,
        redirected: bool,
        status: u16,
        status_text: &str,
        headers: &[(String, String)],
        body: Option<Vec<u8>>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let headers_obj = self.alloc_headers_from_pairs(headers)?;
        let proto = self.fetch_proto(KEY_RESPONSE_PROTO)?;
        let cell = self.alloc_with(|token| {
            let mut c = JsCell::blank(KIND_ORDINARY);
            c.proto = token.field(proto);
            c.primitive_id = BRAND_RESPONSE;
            c
        })?;
        let type_v = self.new_string(resp_type)?;
        let url_v = self.new_string(url)?;
        let st_v = self.new_string(status_text)?;
        self.def_val(
            cell,
            &PKey::Str("\0type".to_owned()),
            type_v,
            false,
            false,
            true,
        )?;
        self.def_val(
            cell,
            &PKey::Str("\0url".to_owned()),
            url_v,
            false,
            false,
            true,
        )?;
        self.def_val(
            cell,
            &PKey::Str("\0redirected".to_owned()),
            Val::bool(redirected),
            false,
            false,
            true,
        )?;
        self.def_val(
            cell,
            &PKey::Str("\0status".to_owned()),
            Val::number(f64::from(status)),
            false,
            false,
            true,
        )?;
        self.def_val(
            cell,
            &PKey::Str("\0statusText".to_owned()),
            st_v,
            false,
            false,
            true,
        )?;
        self.def_val(
            cell,
            &PKey::Str("\0headers".to_owned()),
            headers_obj,
            false,
            false,
            true,
        )?;
        self.attach_body_bytes(cell, body)?;
        Ok(Val::from_cell(cell))
    }

    fn parse_response_init(
        &mut self,
        init: Val<'gc>,
        has_init: bool,
    ) -> Result<(u16, String, HeaderList), Fail<'gc>> {
        let mut status: u16 = 200;
        let mut status_text = String::new();
        let mut header_pairs = Vec::new();
        if has_init && !self.is_nullish(init) {
            if !self.is_object(init)? {
                return Err(self.type_error("ResponseInit must be an object"));
            }
            let sv = self.get_str(init, "status")?;
            if !self.is_undefined(sv) {
                let n = self.to_number(sv)?;
                if !n.is_finite() || !(200.0..=599.0).contains(&n.trunc()) {
                    return Err(self.range_error("Response status must be in the range 200 to 599"));
                }
                status = n.trunc() as u16;
            }
            let stv = self.get_str(init, "statusText")?;
            if !self.is_undefined(stv) {
                let s = self.to_string(stv)?;
                if s.chars()
                    .any(|c| c == '\r' || c == '\n' || (c as u32) > 0xFF)
                {
                    return Err(self.type_error("Invalid Response statusText"));
                }
                status_text = s;
            }
            let hv = self.get_str(init, "headers")?;
            if !self.is_undefined(hv) {
                let h_obj = self.alloc_headers_from_pairs(&[])?;
                if let Some(hc) = h_obj.cell {
                    self.headers_fill(hc, hv)?;
                    header_pairs = self.headers_load_pairs(hc)?;
                }
            }
        }
        Ok((status, status_text, header_pairs))
    }

    fn response_construct(
        &mut self,
        body_arg: Val<'gc>,
        init_arg: Val<'gc>,
        arg_count: usize,
        new_target: Val<'gc>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !construct {
            return Err(self.type_error("Constructor Response requires 'new'"));
        }
        let (status, status_text, mut headers) =
            self.parse_response_init(init_arg, arg_count >= 2)?;
        let body = if arg_count == 0 || self.is_nullish(body_arg) {
            None
        } else {
            let (bytes, default_ct) = self.extract_body_init(body_arg)?;
            if matches!(status, 101 | 204 | 205 | 304) {
                return Err(self.type_error("Response with null body status cannot have a body"));
            }
            if let Some(ct) = default_ct
                && !headers.iter().any(|(k, _)| k == "content-type")
            {
                headers.push(("content-type".to_owned(), ct.to_owned()));
            }
            Some(bytes)
        };
        let resp =
            self.alloc_response_object("default", "", false, status, &status_text, &headers, body)?;
        apply_new_target(self, resp, new_target)
    }

    fn response_error_static(&mut self) -> Result<Val<'gc>, Fail<'gc>> {
        self.alloc_response_object("error", "", false, 0, "", &[], None)
    }

    fn response_redirect_static(
        &mut self,
        url_arg: Val<'gc>,
        status_arg: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        let raw_url = self.to_string(url_arg)?;
        let resolved = self.resolve_fetch_url(&raw_url)?;
        let status: u16 = if arg_count < 2 || self.is_undefined(status_arg) {
            302
        } else {
            let n = self.to_number(status_arg)?;
            n.trunc() as u16
        };
        if !matches!(status, 301 | 302 | 303 | 307 | 308) {
            return Err(self.range_error("Invalid redirect status code"));
        }
        self.alloc_response_object(
            "default",
            "",
            false,
            status,
            "",
            &[("location".to_owned(), resolved)],
            None,
        )
    }

    fn response_json_static(
        &mut self,
        data: Val<'gc>,
        init: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        let win = self.window_object()?;
        let json_ns = self.get_str(win, "JSON")?;
        let stringify = self.get_str(json_ns, "stringify")?;
        let serialized = self.call_value(stringify, json_ns, &[data], CallMode::Call)?;
        if self.is_undefined(serialized) {
            return Err(self.type_error("Value is not JSON serializable"));
        }
        let json_text = self.to_string(serialized)?;
        let (status, status_text, mut headers) = self.parse_response_init(init, arg_count >= 2)?;
        if matches!(status, 101 | 204 | 205 | 304) {
            return Err(self.type_error("Response with null body status cannot have a body"));
        }
        if !headers.iter().any(|(k, _)| k == "content-type") {
            headers.push(("content-type".to_owned(), "application/json".to_owned()));
        }
        self.alloc_response_object(
            "default",
            "",
            false,
            status,
            &status_text,
            &headers,
            Some(json_text.into_bytes()),
        )
    }

    fn response_clone(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.fetch_branded_cell(this, BRAND_RESPONSE)?;
        let obj = Val::from_cell(cell);
        let value = self.get_str(obj, "\0bodyUsed")?;
        if self.as_bool(value) == Some(true) {
            return Err(self.type_error("Cannot clone a Response whose body is already used"));
        }
        let resp_type = self.string_property(obj, "\0type")?;
        let url = self.string_property(obj, "\0url")?;
        let value = self.get_str(obj, "\0redirected")?;
        let redirected = self.as_bool(value) == Some(true);
        let status = self.number_property(obj, "\0status")? as u16;
        let status_text = self.string_property(obj, "\0statusText")?;
        let pairs = if let Some(hc) = self.get_str(obj, "\0headers")?.cell {
            self.headers_load_pairs(hc)?
        } else {
            Vec::new()
        };
        let body = self.read_stored_body(obj)?;
        self.alloc_response_object(
            &resp_type,
            &url,
            redirected,
            status,
            &status_text,
            &pairs,
            body,
        )
    }

    // --- fetch(input, init?) (WHATWG Fetch §5.6) ---

    fn window_fetch(
        &mut self,
        input: Val<'gc>,
        init: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let promise = self.new_async_promise()?;
        let req = match self.request_build(input, init, arg_count) {
            Ok(r) => r,
            Err(Fail::Throw(reason)) => {
                self.async_reject_result(promise, reason)?;
                return Ok(Val::from_cell(promise));
            }
            Err(fail) => return Err(fail),
        };

        let signal = self.get_str(req, "\0signal")?;
        if !self.is_nullish(signal) && self.abort_value_aborted(signal)? {
            let reason = self.get_str(signal, "reason")?;
            self.async_reject_result(promise, reason)?;
            return Ok(Val::from_cell(promise));
        }

        let url = self.string_property(req, "\0url")?;
        let method = self.string_property(req, "\0method")?;
        let mode = self.string_property(req, "\0mode")?;
        let credentials = self.string_property(req, "\0credentials")?;
        let headers = if let Some(hc) = self.get_str(req, "\0headers")?.cell {
            self.headers_load_pairs(hc)?
        } else {
            Vec::new()
        };
        let body = self.read_stored_body(req)?.unwrap_or_default();

        // No CORS preflight or opaque responses yet. Only expose same-origin HTTP(S).
        let base_cell = self
            .scope
            .handle_from_named_root::<JsCell>(URL_BASE_ROOT)
            .map_err(fail_gc)?;
        let base_text = self.scope.get(base_cell).map_err(fail_gc)?.text.clone();
        let origin = ParsedUrl::parse(&base_text).ok().map(|base| base.origin());
        let allowed = |href: &str| {
            ParsedUrl::parse(href).is_ok_and(|target| {
                matches!(target.scheme(), "http" | "https")
                    && target.username().is_empty()
                    && target.password().is_empty()
                    && Some(target.origin()) == origin
            })
        };
        if !allowed(&url) {
            let err = self.make_type_error_val("Fetch requires a same-origin HTTP(S) URL")?;
            self.async_reject_result(promise, err)?;
            return Ok(Val::from_cell(promise));
        }

        let host_req = HostFetchRequest {
            url: url.clone(),
            method,
            headers,
            body,
            mode,
            credentials,
        };

        let host_outcome = {
            let Some(mut fetch_host) = self.fetch_host.take() else {
                let err = self.make_type_error_val("Failed to fetch: network host unavailable")?;
                self.async_reject_result(promise, err)?;
                return Ok(Val::from_cell(promise));
            };
            let res = fetch_host.fetch(&host_req);
            self.fetch_host = Some(fetch_host);
            res
        };

        match host_outcome {
            Ok(resp) => {
                let final_url = if resp.url.is_empty() { url } else { resp.url };
                if !allowed(&final_url) {
                    let err = self.make_type_error_val("Cross-origin fetch redirect blocked")?;
                    self.async_reject_result(promise, err)?;
                    return Ok(Val::from_cell(promise));
                }
                let body_opt = if matches!(resp.status, 101 | 204 | 205 | 304) {
                    None
                } else {
                    Some(resp.body)
                };
                let js_resp = self.alloc_response_object(
                    "basic",
                    &final_url,
                    resp.redirected,
                    resp.status,
                    &resp.status_text,
                    &resp.headers,
                    body_opt,
                )?;
                self.async_resolve_result(promise, js_resp)?;
            }
            Err(err_msg) => {
                let err = self.make_type_error_val(&format!("Failed to fetch: {err_msg}"))?;
                self.async_reject_result(promise, err)?;
            }
        }
        Ok(Val::from_cell(promise))
    }
}
