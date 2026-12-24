//! WHATWG Fetch API: `Headers`, `Request`, `Response`, and `fetch()`.
//!
//! Spec: WHATWG Fetch §§2.2 (`Headers` list & guards), 4 (`fetching`, CORS,
//! preflight, `data:` & `blob:` schemes, redirect modes), 5.1 (`Headers`),
//! 5.2 (`Body` mixin with `ReadableStream`, `Blob`, `FormData`), 5.4 (`Request`),
//! 5.5 (`Response`), and 5.6 (`fetch`).

use std::collections::BTreeMap;
use std::time::Duration;

use ae_gc::{ExternalTypeTag, Gc, GcError, GcScope};
use ae_url::Url as ParsedUrl;

use super::exec_run::fail_gc;
use super::streams_blob::normalize_blob_mime;
use super::{CallMode, Fail, Interp, PKey, Val, host};
use crate::cell::{
    JsCell, KIND_ARRAY_BUFFER, KIND_DATA_VIEW, KIND_FUNCTION, KIND_ORDINARY,
    KIND_SHARED_ARRAY_BUFFER, KIND_STRING, KIND_TYPED_ARRAY, KIND_URL_SEARCH_PARAMS, Key,
};
use crate::native::{
    DOM_CACHE_ROOT, SYM_ITERATOR, SYM_TO_STRING_TAG, URL_BASE_ROOT, apply_new_target,
    def_accessor_pair, def_gc, def_gc_key, make_fn,
};

pub(crate) type HeaderList = Vec<(String, String)>;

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
    /// Request redirect mode (`"follow"`, `"error"`, `"manual"`).
    pub redirect: String,
}

/// Response record returned by the embedder's [`FetchHost`].
///
/// Spec: WHATWG Fetch §2.2.6 (`response`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostFetchResponse {
    /// Final URL after any redirects.
    pub url: String,
    /// HTTP status code (`200..=599`, or `0` for filtered opaque responses).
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

/// Maximum total body bytes permitted across all in-flight keepalive/beacon fetches.
///
/// Spec: WHATWG Fetch §4.6, W3C Beacon §3.1.
pub(crate) const KEEPALIVE_BYTE_BUDGET: usize = 64 * 1024;

/// Opaque handle identifying one in-flight asynchronous request started via
/// [`FetchHost::start`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FetchId(pub u64);

/// Response status line and headers delivered before body chunks on an async fetch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostFetchHead {
    /// Final URL for this response hop.
    pub url: String,
    /// HTTP status code.
    pub status: u16,
    /// HTTP status reason phrase.
    pub status_text: String,
    /// Ordered `(name, value)` response header pairs.
    pub headers: HeaderList,
    /// Whether this response already traversed redirects inside the host.
    pub redirected: bool,
}

/// Non-blocking event emitted for one in-flight [`FetchId`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FetchEvent {
    /// Response status and headers arrived; body chunks may follow.
    Head(HostFetchHead),
    /// Next response body chunk.
    Data(Vec<u8>),
    /// Response completed cleanly.
    End,
    /// Request failed or was cancelled.
    Failed(String),
}

/// Embedder transport backing `WindowOrWorkerGlobalScope.fetch()` and `XMLHttpRequest`.
///
/// Spec: WHATWG Fetch §4 (fetching) and SPEC.md §6 (partitioned networking).
pub trait FetchHost {
    /// Executes one synchronous fetch (used by sync `XMLHttpRequest` and legacy embedders);
    /// `Err` becomes a `TypeError` network rejection on the returned `Promise` (Fetch §4.1).
    fn fetch(&mut self, request: &HostFetchRequest) -> Result<HostFetchResponse, String>;

    /// Whether this host executes requests asynchronously without blocking the JS thread.
    fn supports_async(&self) -> bool {
        false
    }

    /// Starts one non-blocking request on the host's networking backend.
    fn start(&mut self, _request: &HostFetchRequest) -> Result<FetchId, String> {
        Err("asynchronous fetch unavailable".to_owned())
    }

    /// Starts one non-blocking request carrying the Fetch `keepalive` hint.
    fn start_with_keepalive(
        &mut self,
        request: &HostFetchRequest,
        _keepalive: bool,
    ) -> Result<FetchId, String> {
        self.start(request)
    }

    /// Drains ready asynchronous events without blocking.
    fn poll(&mut self) -> Vec<(FetchId, FetchEvent)> {
        Vec::new()
    }

    /// Waits up to `timeout` until asynchronous events may be ready to poll.
    /// Returns `true` when the caller should re-poll immediately.
    fn wait_for_events(&mut self, _timeout: Duration) -> bool {
        false
    }

    /// Cancels an in-flight request (`AbortController.abort()` / `xhr.abort()`).
    fn cancel(&mut self, _id: FetchId) {}

    /// Grants additional body delivery credit for streaming flow control.
    fn credit(&mut self, _id: FetchId, _bytes: usize) {}

    /// Whether at least one asynchronous request is still active on the host.
    fn has_pending(&self) -> bool {
        false
    }
}

#[derive(Debug, Clone)]
pub(crate) struct FetchHopState {
    pub(crate) url: String,
    pub(crate) method: String,
    pub(crate) mode: String,
    pub(crate) credentials: String,
    pub(crate) redirect: String,
    pub(crate) headers: HeaderList,
    pub(crate) body: Vec<u8>,
    pub(crate) reject_url_credentials: bool,
    pub(crate) doc_origin: Option<ae_url::Origin>,
    pub(crate) doc_origin_serialized: String,
    pub(crate) redirects: u8,
    pub(crate) crossed_origin: bool,
    pub(crate) is_same_origin: bool,
    pub(crate) with_cors_credentials: bool,
    pub(crate) wire_credentials: &'static str,
    pub(crate) keepalive: bool,
}

#[derive(Debug, Clone)]
pub(crate) enum PendingOpOwner {
    Fetch,
    Xhr {
        key: String,
        send_gen: f64,
        has_body: bool,
        req_len: f64,
        head_sent: bool,
        resp_body: Vec<u8>,
        expected_total: f64,
    },
}

#[derive(Debug, Clone)]
pub(crate) struct PendingFetchOp {
    pub(crate) owner: PendingOpOwner,
    pub(crate) hop: FetchHopState,
    pub(crate) last_req: HostFetchRequest,
    pub(crate) preflight_unsafe_headers: Option<Vec<String>>,
    pub(crate) preflight_head: Option<HostFetchHead>,
    pub(crate) keepalive_reserved: usize,
    pub(crate) head_resolved: bool,
}

/// Pure-Rust registry of in-flight asynchronous fetches (holds zero GC pointers;
/// JS task cells are rooted in `DOM_CACHE_ROOT["\0pendingFetches"]`).
#[derive(Debug, Default)]
pub(crate) struct PendingFetches {
    pub(crate) ops: BTreeMap<FetchId, PendingFetchOp>,
    pub(crate) keepalive_bytes: usize,
}

impl PendingFetches {
    pub(crate) fn is_empty(&self) -> bool {
        self.ops.is_empty()
    }

    pub(crate) fn remove(&mut self, id: FetchId) -> Option<PendingFetchOp> {
        let op = self.ops.remove(&id)?;
        self.keepalive_bytes = self.keepalive_bytes.saturating_sub(op.keepalive_reserved);
        Some(op)
    }

    pub(crate) fn find_xhr(&self, key: &str) -> Option<FetchId> {
        self.ops.iter().find_map(|(&id, op)| match &op.owner {
            PendingOpOwner::Xhr { key: op_key, .. } if op_key == key => Some(id),
            _ => None,
        })
    }
}

enum HopPlan {
    Send {
        hop: FetchHopState,
        host_req: HostFetchRequest,
    },
    Preflight {
        hop: FetchHopState,
        pre_req: HostFetchRequest,
        host_req: HostFetchRequest,
        unsafe_headers: Vec<String>,
    },
    Error(String),
}

enum HeadDecision {
    Redirect {
        next_hop: FetchHopState,
    },
    OpaqueRedirect {
        url: String,
    },
    Opaque,
    Response {
        resp_type: &'static str,
        final_url: String,
        redirected: bool,
        status: u16,
        status_text: String,
        headers: HeaderList,
        suppress_body: bool,
    },
    Error(String),
}

const KEY_PENDING_FETCHES: &str = "\0pendingFetches";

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
pub(crate) const N_HEADERS_ITER_NEXT: u32 = 3646;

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
pub(crate) const N_REQUEST_REFERRER_POLICY: u32 = 3661;
pub(crate) const N_REQUEST_KEEPALIVE: u32 = 3662;
pub(crate) const N_REQUEST_IS_RELOAD_NAV: u32 = 3663;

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

pub(crate) const N_BODY_STREAM: u32 = 3677;
pub(crate) const N_BODY_USED: u32 = 3678;
pub(crate) const N_BODY_TEXT: u32 = 3679;
pub(crate) const N_BODY_JSON: u32 = 3680;
pub(crate) const N_BODY_ARRAY_BUFFER: u32 = 3681;
pub(crate) const N_BODY_BYTES: u32 = 3682;
pub(crate) const N_BODY_BLOB: u32 = 3683;
pub(crate) const N_BODY_FORM_DATA: u32 = 3684;

pub(crate) const N_WINDOW_FETCH: u32 = 3685;

// Extra Fetch native IDs in 4036..=4060.
pub(crate) const N_FETCH_EXT_BASE: u32 = 4036;
pub(crate) const N_REQUEST_IS_HISTORY_NAV: u32 = 4036;
pub(crate) const N_REQUEST_DUPLEX: u32 = 4037;
pub(crate) const N_FETCH_TASK_RUN: u32 = 4038;
pub(crate) const N_FETCH_ABORT_FIRED: u32 = 4039;
pub(crate) const N_BODY_STREAM_CONSUMED: u32 = 4040;
pub(crate) const N_BODY_STREAM_REJECTED: u32 = 4041;
pub(crate) const N_FETCH_REQ_BODY_READY: u32 = 4042;
pub(crate) const N_FETCH_REQ_BODY_FAILED: u32 = 4043;
pub(crate) const N_FETCH_EXT_LAST: u32 = 4045;

const BRAND_HEADERS: u32 = 0x4844_5253;
const BRAND_HEADERS_ITER: u32 = 0x4844_4954;
const BRAND_REQUEST: u32 = 0x5245_5155;
const BRAND_RESPONSE: u32 = 0x5245_5350;

const KEY_HEADERS_PROTO: &str = "\0fetchHeadersProto";
const KEY_HEADERS_ITER_PROTO: &str = "\0fetchHeadersIterProto";
const KEY_REQUEST_PROTO: &str = "\0fetchRequestProto";
const KEY_RESPONSE_PROTO: &str = "\0fetchResponseProto";

const VALID_REFERRER_POLICIES: &[&str] = &[
    "",
    "no-referrer",
    "no-referrer-when-downgrade",
    "same-origin",
    "origin",
    "strict-origin",
    "origin-when-cross-origin",
    "strict-origin-when-cross-origin",
    "unsafe-url",
];

/// Whether `id` belongs to `fetch_api`.
pub(crate) fn owns(id: u32) -> bool {
    (N_HEADERS_CTOR..=N_WINDOW_FETCH).contains(&id)
        || (N_FETCH_EXT_BASE..=N_FETCH_EXT_LAST).contains(&id)
}

/// Dispatches `fetch_api` natives.
pub(crate) fn call<'gc>(
    vm: &mut Interp<'gc>,
    id: u32,
    callee: Val<'gc>,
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
        N_HEADERS_ITER_NEXT => vm.headers_iterator_next(this),

        N_REQUEST_CTOR => vm.request_construct(arg(0), arg(1), args.len(), new_target, construct),
        N_REQUEST_METHOD => vm.fetch_obj_prop(this, BRAND_REQUEST, "\0method"),
        N_REQUEST_URL => vm.fetch_obj_prop(this, BRAND_REQUEST, "\0url"),
        N_REQUEST_HEADERS => vm.fetch_obj_prop(this, BRAND_REQUEST, "\0headers"),
        N_REQUEST_MODE => vm.fetch_obj_prop(this, BRAND_REQUEST, "\0mode"),
        N_REQUEST_CREDENTIALS => vm.fetch_obj_prop(this, BRAND_REQUEST, "\0credentials"),
        N_REQUEST_CACHE => vm.fetch_obj_prop(this, BRAND_REQUEST, "\0cache"),
        N_REQUEST_REDIRECT => vm.fetch_obj_prop(this, BRAND_REQUEST, "\0redirect"),
        N_REQUEST_REFERRER => vm.fetch_obj_prop(this, BRAND_REQUEST, "\0referrer"),
        N_REQUEST_REFERRER_POLICY => vm.fetch_obj_prop(this, BRAND_REQUEST, "\0referrerPolicy"),
        N_REQUEST_INTEGRITY => vm.fetch_obj_prop(this, BRAND_REQUEST, "\0integrity"),
        N_REQUEST_KEEPALIVE => vm.fetch_obj_prop(this, BRAND_REQUEST, "\0keepalive"),
        N_REQUEST_IS_RELOAD_NAV => vm.fetch_obj_prop(this, BRAND_REQUEST, "\0isReloadNavigation"),
        N_REQUEST_IS_HISTORY_NAV => vm.fetch_obj_prop(this, BRAND_REQUEST, "\0isHistoryNavigation"),
        N_REQUEST_DUPLEX => vm.fetch_obj_prop(this, BRAND_REQUEST, "\0duplex"),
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

        N_BODY_STREAM => vm.body_stream_getter(this),
        N_BODY_USED => vm.body_used_getter(this),
        N_BODY_TEXT => vm.body_consume_promise(this, BodyFormat::Text),
        N_BODY_JSON => vm.body_consume_promise(this, BodyFormat::Json),
        N_BODY_ARRAY_BUFFER => vm.body_consume_promise(this, BodyFormat::ArrayBuffer),
        N_BODY_BYTES => vm.body_consume_promise(this, BodyFormat::Bytes),
        N_BODY_BLOB => vm.body_consume_promise(this, BodyFormat::Blob),
        N_BODY_FORM_DATA => vm.body_consume_promise(this, BodyFormat::FormData),

        N_WINDOW_FETCH => vm.window_fetch(arg(0), arg(1), args.len()),
        N_FETCH_TASK_RUN => vm.fetch_on_task_run(callee),
        N_FETCH_ABORT_FIRED => vm.fetch_on_abort_fired(callee),
        N_BODY_STREAM_CONSUMED => vm.body_on_stream_consumed(callee, arg(0)),
        N_BODY_STREAM_REJECTED => vm.body_on_stream_rejected(callee, arg(0)),
        N_FETCH_REQ_BODY_READY => vm.fetch_on_req_body_ready(callee, arg(0)),
        N_FETCH_REQ_BODY_FAILED => vm.fetch_on_req_body_failed(callee, arg(0)),
        _ => Err(host(format!("unknown fetch_api native {id}"))),
    }
}

#[derive(Clone, Copy)]
enum BodyFormat {
    Text = 0,
    Json = 1,
    ArrayBuffer = 2,
    Bytes = 3,
    Blob = 4,
    FormData = 5,
}

impl BodyFormat {
    fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Json,
            2 => Self::ArrayBuffer,
            3 => Self::Bytes,
            4 => Self::Blob,
            5 => Self::FormData,
            _ => Self::Text,
        }
    }
}

fn proto_with_tag<'gc>(
    scope: &mut GcScope<'gc>,
    parent_proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    tag_name: &str,
) -> Result<Gc<'gc, JsCell>, GcError> {
    let proto = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_ORDINARY);
        cell.set_proto(token.field(parent_proto));
        cell
    })?;
    let tag = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_STRING);
        cell.set_extensible(false);
        cell.assign_text(tag_name);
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

fn install_body_mixin<'gc>(
    scope: &mut GcScope<'gc>,
    proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
) -> Result<(), GcError> {
    let body_get = make_fn(scope, "get body", 0, N_BODY_STREAM, function_proto, false)?;
    def_accessor_pair(scope, proto, "body", Some(body_get), None)?;
    let used_get = make_fn(scope, "get bodyUsed", 0, N_BODY_USED, function_proto, false)?;
    def_accessor_pair(scope, proto, "bodyUsed", Some(used_get), None)?;
    for (name, id) in [
        ("text", N_BODY_TEXT),
        ("json", N_BODY_JSON),
        ("arrayBuffer", N_BODY_ARRAY_BUFFER),
        ("bytes", N_BODY_BYTES),
        ("blob", N_BODY_BLOB),
        ("formData", N_BODY_FORM_DATA),
    ] {
        let f = make_fn(scope, name, 0, id, function_proto, false)?;
        def_gc(scope, proto, name, f, true, true, true)?;
    }
    Ok(())
}

/// Installs `Headers`, `Request`, `Response`, and `fetch` onto `global` and `cache`.
#[allow(clippy::too_many_lines)]
pub(crate) fn install<'gc>(
    scope: &mut GcScope<'gc>,
    global: Gc<'gc, JsCell>,
    cache: Gc<'gc, JsCell>,
    object_proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
) -> Result<(), GcError> {
    // 1. Headers & %HeadersIteratorPrototype%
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
        Key::Sym(SYM_ITERATOR),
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

    let iter_root = scope
        .handle_from_named_root::<JsCell>("iterator.proto")
        .unwrap_or(object_proto);
    let headers_iter_proto = proto_with_tag(scope, iter_root, string_proto, "Headers Iterator")?;
    let iter_next_fn = make_fn(scope, "next", 0, N_HEADERS_ITER_NEXT, function_proto, false)?;
    def_gc(
        scope,
        headers_iter_proto,
        "next",
        iter_next_fn,
        true,
        true,
        true,
    )?;
    def_gc(
        scope,
        cache,
        KEY_HEADERS_ITER_PROTO,
        headers_iter_proto,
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
        ("referrerPolicy", N_REQUEST_REFERRER_POLICY),
        ("integrity", N_REQUEST_INTEGRITY),
        ("keepalive", N_REQUEST_KEEPALIVE),
        ("isReloadNavigation", N_REQUEST_IS_RELOAD_NAV),
        ("isHistoryNavigation", N_REQUEST_IS_HISTORY_NAV),
        ("duplex", N_REQUEST_DUPLEX),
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
pub(crate) fn is_valid_header_name(name: &str) -> bool {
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

pub(crate) fn is_byte_string(s: &str) -> bool {
    s.chars().all(|c| (c as u32) <= 0xFF)
}

/// WHATWG Fetch §2.2.2 header value normalization and validation.
pub(crate) fn normalize_header_value(raw: &str) -> Option<String> {
    let trimmed = raw.trim_matches(|c| matches!(c, ' ' | '\t' | '\r' | '\n'));
    if trimmed
        .chars()
        .any(|c| c == '\0' || c == '\r' || c == '\n' || (c as u32) > 0xFF)
    {
        return None;
    }
    Some(trimmed.to_owned())
}

/// WHATWG Fetch §2.2.2 forbidden request-header check.
pub(crate) fn is_forbidden_request_header(lower_name: &str, value: &str) -> bool {
    match lower_name {
        "accept-charset"
        | "accept-encoding"
        | "access-control-request-headers"
        | "access-control-request-method"
        | "access-control-request-private-network"
        | "connection"
        | "content-length"
        | "cookie"
        | "cookie2"
        | "date"
        | "dnt"
        | "expect"
        | "host"
        | "keep-alive"
        | "origin"
        | "referer"
        | "set-cookie"
        | "te"
        | "trailer"
        | "transfer-encoding"
        | "upgrade"
        | "via" => true,
        "x-http-method" | "x-http-method-override" | "x-method-override" => value
            .split(',')
            .map(|m| m.trim_matches(|c| matches!(c, ' ' | '\t' | '\r' | '\n')))
            .any(|m| {
                m.eq_ignore_ascii_case("CONNECT")
                    || m.eq_ignore_ascii_case("TRACE")
                    || m.eq_ignore_ascii_case("TRACK")
            }),
        _ => lower_name.starts_with("proxy-") || lower_name.starts_with("sec-"),
    }
}

fn is_cors_unsafe_request_header_byte(b: u8) -> bool {
    (b < 0x20 && b != 0x09)
        || matches!(
            b,
            b'"' | b'('
                | b')'
                | b':'
                | b'<'
                | b'>'
                | b'?'
                | b'@'
                | b'['
                | b'\\'
                | b']'
                | b'{'
                | b'}'
                | 0x7F
        )
}

pub(crate) fn parse_simple_mime_essence(raw: &str) -> Option<String> {
    let trimmed = raw.trim_matches(|c| matches!(c, ' ' | '\t' | '\r' | '\n'));
    let (essence, params) = match trimmed.split_once(';') {
        Some((e, p)) => (e, Some(p)),
        None => (trimmed, None),
    };
    let (ty, sub) = essence.split_once('/')?;
    let ty = ty.trim_end_matches([' ', '\t']);
    if ty != essence.split_once('/')?.0 || !is_valid_header_name(ty) {
        return None;
    }
    let sub_trimmed = sub.trim_end_matches([' ', '\t', '\r', '\n']);
    if sub.starts_with([' ', '\t']) || !is_valid_header_name(sub_trimmed) {
        return None;
    }
    if let Some(rest) = params {
        for seg in rest.split(';') {
            let s = seg.trim_matches([' ', '\t', '\r', '\n']);
            if s.is_empty() {
                continue;
            }
            let Some((pk, pv)) = s.split_once('=') else {
                continue;
            };
            if pk.is_empty() || pk.ends_with([' ', '\t']) || !is_valid_header_name(pk) {
                continue;
            }
            if pv.starts_with('"') && !pv.ends_with('"') {
                return None;
            }
        }
    }
    Some(format!(
        "{}/{}",
        ty.to_ascii_lowercase(),
        sub_trimmed.to_ascii_lowercase()
    ))
}

/// WHATWG Fetch §2.2.2 CORS-safelisted request-header check (also used for
/// `no-cors` request guard and CORS preflight detection).
fn is_cors_safelisted_request_header(lower_name: &str, value: &str) -> bool {
    if value.len() > 128 {
        return false;
    }
    match lower_name {
        "accept" => !value.bytes().any(is_cors_unsafe_request_header_byte),
        "accept-language" | "content-language" => value.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b' ' | b'*' | b',' | b'-' | b'.' | b';' | b'=')
        }),
        "content-type" => {
            if value.bytes().any(is_cors_unsafe_request_header_byte) {
                return false;
            }
            matches!(
                parse_simple_mime_essence(value).as_deref(),
                Some("application/x-www-form-urlencoded" | "multipart/form-data" | "text/plain")
            )
        }
        "range" => {
            // Simple single range `bytes=start-end` without commas.
            let lower = value.to_ascii_lowercase();
            let Some(spec) = lower.strip_prefix("bytes=") else {
                return false;
            };
            let Some((start, end)) = spec.split_once('-') else {
                return false;
            };
            if start.is_empty() || !start.bytes().all(|b| b.is_ascii_digit()) {
                return false;
            }
            if !end.is_empty() && !end.bytes().all(|b| b.is_ascii_digit()) {
                return false;
            }
            if let (Ok(s_num), Ok(e_num)) = (start.parse::<u64>(), end.parse::<u64>())
                && s_num > e_num
            {
                return false;
            }
            true
        }
        _ => false,
    }
}

fn is_no_cors_safelisted_request_header(lower_name: &str, value: &str) -> bool {
    matches!(
        lower_name,
        "accept" | "accept-language" | "content-language" | "content-type"
    ) && is_cors_safelisted_request_header(lower_name, value)
}

/// WHATWG Fetch §2.2.1 forbidden method check (`CONNECT`, `TRACE`, `TRACK`).
pub(crate) fn is_forbidden_method(raw: &str) -> bool {
    raw.eq_ignore_ascii_case("CONNECT")
        || raw.eq_ignore_ascii_case("TRACE")
        || raw.eq_ignore_ascii_case("TRACK")
}

/// WHATWG Fetch §2.2.1 method uppercase normalization (without forbidding).
pub(crate) fn normalize_method_casing(raw: &str) -> String {
    for std_m in ["DELETE", "GET", "HEAD", "OPTIONS", "POST", "PUT"] {
        if raw.eq_ignore_ascii_case(std_m) {
            return std_m.to_owned();
        }
    }
    raw.to_owned()
}

/// WHATWG Fetch §2.2.1 method normalization and forbidden-method check.
pub(crate) fn normalize_method(raw: &str) -> Option<String> {
    if !is_valid_header_name(raw) || is_forbidden_method(raw) {
        return None;
    }
    Some(normalize_method_casing(raw))
}

/// WHATWG Fetch §2.8 bad ports list.
fn is_bad_port(port: u16) -> bool {
    matches!(
        port,
        1 | 7
            | 9
            | 11
            | 13
            | 15
            | 17
            | 19
            | 20
            | 21
            | 22
            | 23
            | 25
            | 37
            | 42
            | 43
            | 53
            | 69
            | 77
            | 79
            | 87
            | 95
            | 101..=104
            | 109..=111
            | 113
            | 115
            | 117
            | 119
            | 123
            | 135
            | 137
            | 139
            | 143
            | 161
            | 179
            | 389
            | 427
            | 465
            | 512..=515
            | 526
            | 530..=532
            | 540
            | 548
            | 554
            | 556
            | 563
            | 587
            | 601
            | 636
            | 989
            | 990
            | 993
            | 995
            | 1719
            | 1720
            | 1723
            | 2049
            | 3659
            | 4045
            | 4190
            | 5060
            | 5061
            | 6000..=6063
            | 6566
            | 6665..=6669
            | 6679
            | 6697
            | 10080
    )
}

fn decode_percent_bytes(input: &str) -> Vec<u8> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    out
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

pub(crate) fn decode_forgiving_base64(raw: &str) -> Option<Vec<u8>> {
    let filtered: Vec<u8> = raw
        .bytes()
        .filter(|b| !matches!(b, b'\t' | b'\n' | b'\x0C' | b'\r' | b' '))
        .collect();
    if filtered.is_empty() {
        return Some(Vec::new());
    }
    let mut stripped = filtered.as_slice();
    if filtered.len().is_multiple_of(4) {
        if stripped.ends_with(b"==") {
            stripped = &stripped[..stripped.len() - 2];
        } else if stripped.ends_with(b"=") {
            stripped = &stripped[..stripped.len() - 1];
        }
    }
    if stripped.len() % 4 == 1 {
        return None;
    }
    let map = |b: u8| -> Option<u32> {
        match b {
            b'A'..=b'Z' => Some(u32::from(b - b'A')),
            b'a'..=b'z' => Some(u32::from(b - b'a' + 26)),
            b'0'..=b'9' => Some(u32::from(b - b'0' + 52)),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    };
    let mut out = Vec::with_capacity((stripped.len() * 3) / 4);
    for chunk in stripped.chunks(4) {
        match chunk.len() {
            4 => {
                let n = (map(chunk[0])? << 18)
                    | (map(chunk[1])? << 12)
                    | (map(chunk[2])? << 6)
                    | map(chunk[3])?;
                out.push(((n >> 16) & 0xFF) as u8);
                out.push(((n >> 8) & 0xFF) as u8);
                out.push((n & 0xFF) as u8);
            }
            3 => {
                let n = (map(chunk[0])? << 12) | (map(chunk[1])? << 6) | map(chunk[2])?;
                out.push(((n >> 10) & 0xFF) as u8);
                out.push(((n >> 2) & 0xFF) as u8);
            }
            2 => {
                let n = (map(chunk[0])? << 6) | map(chunk[1])?;
                out.push(((n >> 4) & 0xFF) as u8);
            }
            _ => return None,
        }
    }
    Some(out)
}

/// WHATWG Fetch `data:` URL processor.
fn parse_data_url(url: &str) -> Option<(String, Vec<u8>)> {
    let rest = url.strip_prefix("data:")?;
    let without_frag = rest.split('#').next().unwrap_or(rest);
    let (meta, encoded_body) = without_frag.split_once(',')?;
    let meta_trimmed = meta.trim_matches(|c| matches!(c, ' ' | '\t' | '\r' | '\n'));
    let mut is_base64 = false;
    let mime_raw = if let Some((before_semi, last_seg)) = meta_trimmed.rsplit_once(';') {
        let last_clean = last_seg.trim_matches(|c| matches!(c, ' ' | '\t'));
        if last_clean.eq_ignore_ascii_case("base64") {
            is_base64 = true;
            before_semi.trim_matches(|c| matches!(c, ' ' | '\t'))
        } else {
            meta_trimmed
        }
    } else {
        meta_trimmed
    };
    let content_type = if mime_raw.is_empty() {
        "text/plain;charset=US-ASCII".to_owned()
    } else if mime_raw.starts_with(';') {
        format!("text/plain{mime_raw}")
    } else {
        mime_raw.to_owned()
    };
    let pct_decoded = decode_percent_bytes(encoded_body);
    let body = if is_base64 {
        let as_ascii = String::from_utf8(pct_decoded).ok()?;
        decode_forgiving_base64(&as_ascii)?
    } else {
        pct_decoded
    };
    Some((content_type, body))
}

pub(crate) struct FetchNetworkParams {
    pub url: String,
    pub method: String,
    pub headers: HeaderList,
    pub body: Vec<u8>,
    pub mode: String,
    pub credentials: String,
    pub redirect: String,
    pub reject_url_credentials: bool,
}

pub(crate) enum FetchNetworkOutcome {
    OpaqueRedirect {
        url: String,
    },
    Opaque,
    Response {
        resp_type: &'static str,
        final_url: String,
        redirected: bool,
        status: u16,
        status_text: String,
        headers: HeaderList,
        body: Vec<u8>,
    },
    Error(String),
}

enum ExtractedBody<'gc> {
    Bytes(Vec<u8>),
    Stream(Val<'gc>),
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

    fn fetch_callback_fn(
        &mut self,
        native_id: u32,
        target: Gc<'gc, JsCell>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let fn_proto = self.function_proto;
        let cell = self.alloc_with(|token| {
            let mut c = JsCell::blank(KIND_FUNCTION);
            c.set_proto(token.field(fn_proto));
            c.set_native_id(native_id);
            c.set_target(token.field(target));
            c
        })?;
        Ok(Val::from_cell(cell))
    }

    fn fetch_callback_target(&mut self, callee: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(fn_cell) = callee.cell else {
            return Err(host("fetch callback callee missing"));
        };
        let target = self
            .scope
            .read_field(fn_cell, |c| c.target())
            .map_err(fail_gc)?
            .ok_or_else(|| host("fetch callback target missing"))?;
        Ok(Val::from_cell(target))
    }

    fn fetch_branded_cell(
        &mut self,
        this: Val<'gc>,
        brand: u32,
    ) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.scope.get(cell).map_err(fail_gc)?.primitive_id() != brand {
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

    pub(crate) fn document_base_url(&mut self) -> Result<Option<ParsedUrl>, Fail<'gc>> {
        let base_cell = self
            .scope
            .handle_from_named_root::<JsCell>(URL_BASE_ROOT)
            .map_err(fail_gc)?;
        let base_text = self
            .scope
            .get(base_cell)
            .map_err(fail_gc)?
            .text()
            .to_owned();
        if base_text.is_empty() {
            Ok(None)
        } else {
            Ok(ParsedUrl::parse(&base_text).ok())
        }
    }

    pub(crate) fn resolve_fetch_url(&mut self, raw: &str) -> Result<String, Fail<'gc>> {
        let base = self.document_base_url()?;
        ParsedUrl::parse_with_base(raw, base.as_ref())
            .map(|u| u.href())
            .map_err(|_| self.type_error(&format!("Failed to parse URL from {raw}")))
    }

    #[allow(clippy::wrong_self_convention)]
    pub(crate) fn to_byte_string(&mut self, val: Val<'gc>) -> Result<String, Fail<'gc>> {
        let s = self.to_string(val)?;
        if !is_byte_string(&s) {
            return Err(self.type_error("Value is not a valid ByteString"));
        }
        Ok(s)
    }

    // --- Headers (WHATWG Fetch §5.1) ---

    fn alloc_headers_with_guard(
        &mut self,
        pairs: &[(String, String)],
        guard: &str,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let proto = self.fetch_proto(KEY_HEADERS_PROTO)?;
        let cell = self.alloc_with(|token| {
            let mut c = JsCell::blank(KIND_ORDINARY);
            c.set_proto(token.field(proto));
            c.set_primitive_id(BRAND_HEADERS);
            c.assign_text(guard);
            c
        })?;
        let val = Val::from_cell(cell);
        self.headers_store_pairs(cell, pairs)?;
        Ok(val)
    }

    fn headers_guard(&mut self, cell: Gc<'gc, JsCell>) -> Result<String, Fail<'gc>> {
        let g = self.scope.get(cell).map_err(fail_gc)?.text().to_owned();
        Ok(if g.is_empty() { "none".to_owned() } else { g })
    }

    fn headers_load_pairs(&mut self, cell: Gc<'gc, JsCell>) -> Result<HeaderList, Fail<'gc>> {
        let keys = self.scope.get(cell).map_err(fail_gc)?.keys_slice().to_vec();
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
            .mutate_cell(cell, |c, _| c.extra_mut().set_keys(flat))
            .map_err(fail_gc)
    }

    fn headers_combined_value(pairs: &[(String, String)], lower_name: &str) -> Option<String> {
        let vals: Vec<&str> = pairs
            .iter()
            .filter(|(k, _)| k == lower_name)
            .map(|(_, v)| v.as_str())
            .collect();
        if vals.is_empty() {
            None
        } else {
            Some(vals.join(", "))
        }
    }

    /// Fetch §5.1 `append` / `set` inner steps respecting `Headers` guard.
    fn headers_mutate_pair(
        &mut self,
        cell: Gc<'gc, JsCell>,
        name: &str,
        value: &str,
        replace: bool,
    ) -> Result<(), Fail<'gc>> {
        if !is_valid_header_name(name) {
            return Err(self.type_error(&format!("Invalid header name: '{name}'")));
        }
        let Some(norm_val) = normalize_header_value(value) else {
            return Err(self.type_error("Invalid header value"));
        };
        let guard = self.headers_guard(cell)?;
        if guard == "immutable" {
            return Err(self.type_error("Headers are immutable"));
        }
        let lower = name.to_ascii_lowercase();
        let mut pairs = self.headers_load_pairs(cell)?;
        if guard == "request" && is_forbidden_request_header(&lower, &norm_val) {
            return Ok(());
        }
        if guard == "request-no-cors" {
            let candidate = if replace {
                norm_val.clone()
            } else if let Some(mut existing) = Self::headers_combined_value(&pairs, &lower) {
                existing.push_str(", ");
                existing.push_str(&norm_val);
                existing
            } else {
                norm_val.clone()
            };
            if !is_no_cors_safelisted_request_header(&lower, &candidate) {
                return Ok(());
            }
        } else if guard == "response" && matches!(lower.as_str(), "set-cookie" | "set-cookie2") {
            return Ok(());
        }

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
        self.headers_store_pairs(cell, &pairs)
    }

    fn headers_fill(&mut self, cell: Gc<'gc, JsCell>, init: Val<'gc>) -> Result<(), Fail<'gc>> {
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
                let inner_iter = self.get_iterator(step)?;
                let inner_next = self.iter_next_method(inner_iter)?;
                let mut items = Vec::with_capacity(2);
                while let Some(elem) = self.iter_step_with(inner_iter, inner_next)? {
                    items.push(self.to_byte_string(elem)?);
                }
                if items.len() != 2 {
                    return Err(self.type_error("Headers sequence entry must have length 2"));
                }
                self.headers_mutate_pair(cell, &items[0], &items[1], false)?;
            }
            return Ok(());
        }
        for key in self.own_property_keys(init)? {
            let Some(desc) = self.own_property(init, &key)? else {
                continue;
            };
            if !desc.enumerable {
                continue;
            }
            let key_str = match &key {
                PKey::Index(i) => i.to_string(),
                PKey::Str(s) => {
                    if !is_byte_string(s) {
                        return Err(self.type_error("Header record key is not a ByteString"));
                    }
                    s.clone().into()
                }
                PKey::Sym(_) => {
                    return Err(self.type_error("Cannot convert a Symbol value to a ByteString"));
                }
            };
            let v = self.get(init, key, init)?;
            let val_str = self.to_byte_string(v)?;
            self.headers_mutate_pair(cell, &key_str, &val_str, false)?;
        }
        Ok(())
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
        let val = self.alloc_headers_with_guard(&[], "none")?;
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
        let name = self.to_byte_string(name_arg)?;
        let value = self.to_byte_string(value_arg)?;
        self.headers_mutate_pair(cell, &name, &value, replace)?;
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
        let name = self.to_byte_string(name_arg)?;
        if !is_valid_header_name(&name) {
            return Err(self.type_error(&format!("Invalid header name: '{name}'")));
        }
        let guard = self.headers_guard(cell)?;
        if guard == "immutable" {
            return Err(self.type_error("Headers are immutable"));
        }
        let lower = name.to_ascii_lowercase();
        if guard == "request" && is_forbidden_request_header(&lower, "") {
            return Ok(Val::undef());
        }
        if guard == "request-no-cors"
            && !matches!(
                lower.as_str(),
                "accept" | "accept-language" | "content-language" | "content-type"
            )
        {
            return Ok(Val::undef());
        }
        if guard == "response" && matches!(lower.as_str(), "set-cookie" | "set-cookie2") {
            return Ok(Val::undef());
        }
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
        let name = self.to_byte_string(name_arg)?;
        if !is_valid_header_name(&name) {
            return Err(self.type_error(&format!("Invalid header name: '{name}'")));
        }
        let lower = name.to_ascii_lowercase();
        let pairs = self.headers_load_pairs(cell)?;
        match Self::headers_combined_value(&pairs, &lower) {
            None => Ok(Val::null()),
            Some(combined) => self.new_string(&combined),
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
        let name = self.to_byte_string(name_arg)?;
        if !is_valid_header_name(&name) {
            return Err(self.type_error(&format!("Invalid header name: '{name}'")));
        }
        let lower = name.to_ascii_lowercase();
        let pairs = self.headers_load_pairs(cell)?;
        Ok(Val::bool(pairs.iter().any(|(k, _)| k == &lower)))
    }

    /// Sorted combined list per WHATWG Fetch §2.2.2 ("sort and combine").
    fn headers_sorted_combined(&mut self, cell: Gc<'gc, JsCell>) -> Result<HeaderList, Fail<'gc>> {
        let mut sorted = self.headers_load_pairs(cell)?;
        sorted.sort_by(|a, b| a.0.cmp(&b.0));
        let mut out: HeaderList = Vec::new();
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
        self.with_native_roots(|vm| {
            let cell_root = vm.root_cell(cell);
            let this_root = vm.root_native(this);
            let callback_root = vm.root_native(callback);
            let this_arg_root = vm.root_native(this_arg);
            let mut idx = 0usize;
            loop {
                let items = vm.headers_sorted_combined(cell_root.get(vm))?;
                let Some((k, v)) = items.get(idx) else {
                    break;
                };
                let vv = vm.new_string(v)?;
                let kv = vm.new_string(k)?;
                vm.call_value(
                    callback_root.get(vm),
                    this_arg_root.get(vm),
                    &[vv, kv, this_root.get(vm)],
                    CallMode::Call,
                )?;
                idx += 1;
            }
            Ok(Val::undef())
        })
    }

    fn headers_iterator(&mut self, this: Val<'gc>, mode: u8) -> Result<Val<'gc>, Fail<'gc>> {
        let _ = self.fetch_branded_cell(this, BRAND_HEADERS)?;
        let proto = self.fetch_proto(KEY_HEADERS_ITER_PROTO)?;
        let iter_cell = self.alloc_with(|token| {
            let mut c = JsCell::blank(KIND_ORDINARY);
            c.set_proto(token.field(proto));
            c.set_primitive_id(BRAND_HEADERS_ITER);
            c
        })?;
        self.def_val(
            iter_cell,
            &PKey::Str("\0target".into()),
            this,
            true,
            false,
            true,
        )?;
        self.def_val(
            iter_cell,
            &PKey::Str("\0index".into()),
            Val::number(0.0),
            true,
            false,
            true,
        )?;
        self.def_val(
            iter_cell,
            &PKey::Str("\0kind".into()),
            Val::number(f64::from(mode)),
            false,
            false,
            true,
        )?;
        Ok(Val::from_cell(iter_cell))
    }

    fn headers_iterator_next(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let iter_cell = self.fetch_branded_cell(this, BRAND_HEADERS_ITER)?;
        let iter_obj = Val::from_cell(iter_cell);
        let target = self.get_str(iter_obj, "\0target")?;
        if self.is_nullish(target) {
            return self.fetch_iter_step_obj(Val::undef(), true);
        }
        let target_cell = self.fetch_branded_cell(target, BRAND_HEADERS)?;
        let items = self.headers_sorted_combined(target_cell)?;
        let index = self.number_property(iter_obj, "\0index")? as usize;
        let Some((k, v)) = items.get(index) else {
            self.set_str(iter_obj, "\0target", Val::null(), true)?;
            return self.fetch_iter_step_obj(Val::undef(), true);
        };
        self.set_str(iter_obj, "\0index", Val::number((index + 1) as f64), true)?;
        let kind = self.number_property(iter_obj, "\0kind")? as u8;
        let val = match kind {
            0 => self.new_string(k)?,
            1 => self.new_string(v)?,
            _ => {
                let pair = self.new_array()?;
                let kv = self.new_string(k)?;
                let vv = self.new_string(v)?;
                self.set_str(pair, "0", kv, true)?;
                self.set_str(pair, "1", vv, true)?;
                pair
            }
        };
        self.fetch_iter_step_obj(val, false)
    }

    fn fetch_iter_step_obj(&mut self, value: Val<'gc>, done: bool) -> Result<Val<'gc>, Fail<'gc>> {
        let obj = self.new_object()?;
        self.set_str(obj, "value", value, true)?;
        self.set_str(obj, "done", Val::bool(done), true)?;
        Ok(obj)
    }

    // --- Body extraction & consumption (WHATWG Fetch §5.2) ---

    pub(crate) fn extract_body_bytes_sync(
        &mut self,
        body: Val<'gc>,
    ) -> Result<(Vec<u8>, Option<String>), Fail<'gc>> {
        if self.is_blob_value(body)? {
            let (bytes, mime) = self.blob_bytes_and_type(body)?;
            let ct = if mime.is_empty() { None } else { Some(mime) };
            return Ok((bytes, ct));
        }
        if self.is_form_data_value(body)? {
            let (bytes, ct) = self.serialize_form_data_multipart(body)?;
            return Ok((bytes, Some(ct)));
        }
        if let Some(cell) = body.cell {
            let kind = self.kind(cell)?;
            if matches!(
                kind,
                KIND_ARRAY_BUFFER | KIND_SHARED_ARRAY_BUFFER | KIND_TYPED_ARRAY | KIND_DATA_VIEW
            ) {
                return Ok((self.text_codec_buffer_source(body)?, None));
            }
            if kind == KIND_URL_SEARCH_PARAMS {
                let text = self.scope.get(cell).map_err(fail_gc)?.text().to_owned();
                return Ok((
                    text.into_bytes(),
                    Some("application/x-www-form-urlencoded;charset=UTF-8".to_owned()),
                ));
            }
        }
        let text = self.to_string(body)?;
        Ok((
            text.into_bytes(),
            Some("text/plain;charset=UTF-8".to_owned()),
        ))
    }

    fn extract_body_init(
        &mut self,
        body: Val<'gc>,
    ) -> Result<(ExtractedBody<'gc>, Option<String>), Fail<'gc>> {
        if self.is_readable_stream_value(body)? {
            if self.readable_stream_is_disturbed_or_locked(body)? {
                return Err(self.type_error("Body ReadableStream is disturbed or locked"));
            }
            return Ok((ExtractedBody::Stream(body), None));
        }
        let (bytes, ct) = self.extract_body_bytes_sync(body)?;
        Ok((ExtractedBody::Bytes(bytes), ct))
    }

    fn attach_body_representation(
        &mut self,
        cell: Gc<'gc, JsCell>,
        body: Option<ExtractedBody<'gc>>,
    ) -> Result<(), Fail<'gc>> {
        match body {
            Some(ExtractedBody::Bytes(vec)) => {
                let u8_arr = self.text_codec_new_uint8_array(vec)?;
                self.def_val(cell, &PKey::Str("\0body".into()), u8_arr, true, false, true)?;
                self.def_val(
                    cell,
                    &PKey::Str("\0stream".into()),
                    Val::undef(),
                    true,
                    false,
                    true,
                )?;
                self.def_val(
                    cell,
                    &PKey::Str("\0hasBody".into()),
                    Val::bool(true),
                    true,
                    false,
                    true,
                )?;
            }
            Some(ExtractedBody::Stream(stream)) => {
                self.def_val(
                    cell,
                    &PKey::Str("\0body".into()),
                    Val::null(),
                    true,
                    false,
                    true,
                )?;
                self.def_val(
                    cell,
                    &PKey::Str("\0stream".into()),
                    stream,
                    true,
                    false,
                    true,
                )?;
                self.def_val(
                    cell,
                    &PKey::Str("\0hasBody".into()),
                    Val::bool(true),
                    true,
                    false,
                    true,
                )?;
            }
            None => {
                self.def_val(
                    cell,
                    &PKey::Str("\0body".into()),
                    Val::null(),
                    true,
                    false,
                    true,
                )?;
                self.def_val(
                    cell,
                    &PKey::Str("\0stream".into()),
                    Val::null(),
                    true,
                    false,
                    true,
                )?;
                self.def_val(
                    cell,
                    &PKey::Str("\0hasBody".into()),
                    Val::bool(false),
                    true,
                    false,
                    true,
                )?;
            }
        }
        self.def_val(
            cell,
            &PKey::Str("\0bodyUsed".into()),
            Val::bool(false),
            true,
            false,
            true,
        )?;
        self.def_val(
            cell,
            &PKey::Str("\0abortReason".into()),
            Val::undef(),
            true,
            false,
            true,
        )
    }

    fn body_receiver_cell(&mut self, this: Val<'gc>) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        let brand = self.scope.get(cell).map_err(fail_gc)?.primitive_id();
        if brand != BRAND_REQUEST && brand != BRAND_RESPONSE {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(cell)
    }

    fn body_has_body(&mut self, obj: Val<'gc>) -> Result<bool, Fail<'gc>> {
        let v = self.get_str(obj, "\0hasBody")?;
        Ok(self.as_bool(v) == Some(true))
    }

    fn body_is_disturbed(&mut self, obj: Val<'gc>) -> Result<bool, Fail<'gc>> {
        if !self.body_has_body(obj)? {
            return Ok(false);
        }
        let used = self.get_str(obj, "\0bodyUsed")?;
        if self.as_bool(used) == Some(true) {
            return Ok(true);
        }
        let stream = self.get_str(obj, "\0stream")?;
        if self.is_readable_stream_value(stream)? {
            return self.readable_stream_is_disturbed(stream);
        }
        Ok(false)
    }

    fn body_is_unusable(&mut self, obj: Val<'gc>) -> Result<bool, Fail<'gc>> {
        if !self.body_has_body(obj)? {
            return Ok(false);
        }
        if self.body_is_disturbed(obj)? {
            return Ok(true);
        }
        let stream = self.get_str(obj, "\0stream")?;
        if self.is_readable_stream_value(stream)? {
            return self.readable_stream_is_locked(stream);
        }
        Ok(false)
    }

    fn body_stream_getter(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.body_receiver_cell(this)?;
        let obj = Val::from_cell(cell);
        if !self.body_has_body(obj)? {
            return Ok(Val::null());
        }
        let existing = self.get_str(obj, "\0stream")?;
        if self.is_readable_stream_value(existing)? {
            return Ok(existing);
        }
        let bytes = self.read_stored_body_bytes(obj)?.unwrap_or_default();
        let stream = self.alloc_readable_stream_from_bytes(bytes)?;
        let used = self.get_str(obj, "\0bodyUsed")?;
        if self.as_bool(used) == Some(true) {
            self.set_str(stream, "\0disturbed", Val::bool(true), true)?;
        }
        let abort_reason = self.get_str(obj, "\0abortReason")?;
        if !self.is_undefined(abort_reason) {
            self.readable_stream_error_now(stream, abort_reason)?;
        }
        self.set_str(obj, "\0stream", stream, true)?;
        Ok(stream)
    }

    fn body_used_getter(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.body_receiver_cell(this)?;
        Ok(Val::bool(self.body_is_disturbed(Val::from_cell(cell))?))
    }

    fn read_stored_body_bytes(&mut self, obj: Val<'gc>) -> Result<Option<Vec<u8>>, Fail<'gc>> {
        if !self.body_has_body(obj)? {
            return Ok(None);
        }
        let b = self.get_str(obj, "\0body")?;
        if self.is_nullish(b) {
            Ok(Some(Vec::new()))
        } else {
            Ok(Some(self.text_codec_buffer_source(b)?))
        }
    }

    fn body_extract_for_clone(
        &mut self,
        obj: Val<'gc>,
    ) -> Result<Option<ExtractedBody<'gc>>, Fail<'gc>> {
        if !self.body_has_body(obj)? {
            return Ok(None);
        }
        let stream = self.get_str(obj, "\0stream")?;
        if self.is_readable_stream_value(stream)? {
            let pair = self.rs_tee(stream)?;
            let b1 = self.get_str(pair, "0")?;
            let b2 = self.get_str(pair, "1")?;
            self.set_str(obj, "\0stream", b1, true)?;
            return Ok(Some(ExtractedBody::Stream(b2)));
        }
        Ok(self.read_stored_body_bytes(obj)?.map(ExtractedBody::Bytes))
    }

    fn body_content_type(&mut self, obj: Val<'gc>) -> Result<String, Fail<'gc>> {
        if let Some(hc) = self.get_str(obj, "\0headers")?.cell {
            let pairs = self.headers_load_pairs(hc)?;
            if let Some(ct) = Self::headers_combined_value(&pairs, "content-type") {
                return Ok(ct);
            }
        }
        Ok(String::new())
    }

    fn body_format_bytes(
        &mut self,
        obj: Val<'gc>,
        bytes: Vec<u8>,
        format: BodyFormat,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        match format {
            BodyFormat::Text => {
                let stripped = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(&bytes);
                let text = String::from_utf8_lossy(stripped);
                self.new_string(&text)
            }
            BodyFormat::Json => {
                let stripped = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(&bytes);
                let text = String::from_utf8_lossy(stripped);
                crate::native::parse_json_value(self, &text)
            }
            BodyFormat::Bytes => self.text_codec_new_uint8_array(bytes),
            BodyFormat::ArrayBuffer => self.alloc_array_buffer(bytes),
            BodyFormat::Blob => {
                let raw_ct = self.body_content_type(obj)?;
                let mime = normalize_blob_mime(&raw_ct);
                self.alloc_blob_object(bytes, &mime)
            }
            BodyFormat::FormData => {
                let raw_ct = self.body_content_type(obj)?;
                self.parse_body_to_form_data(&bytes, &raw_ct)
            }
        }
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
        let brand = self.scope.get(cell).map_err(fail_gc)?.primitive_id();
        if brand != BRAND_REQUEST && brand != BRAND_RESPONSE {
            let err = self.make_type_error_val("Illegal invocation")?;
            self.async_reject_result(promise, err)?;
            return Ok(Val::from_cell(promise));
        }
        let obj = Val::from_cell(cell);
        if self.body_is_unusable(obj)? {
            let err = self.make_type_error_val("Body stream already read or locked")?;
            self.async_reject_result(promise, err)?;
            return Ok(Val::from_cell(promise));
        }
        let abort_reason = self.get_str(obj, "\0abortReason")?;
        if !self.is_undefined(abort_reason) {
            if self.body_has_body(obj)? {
                self.set_str(obj, "\0bodyUsed", Val::bool(true), true)?;
            }
            self.async_reject_result(promise, abort_reason)?;
            return Ok(Val::from_cell(promise));
        }

        // Fetch §5.2 acquires a reader synchronously even when the stream
        // has not yet been exposed through the body getter.
        let stream = self.body_stream_getter(obj)?;
        if !self.is_null(stream) {
            self.set_str(obj, "\0bodyUsed", Val::bool(true), true)?;
            let stream_p = self.readable_stream_consume_bytes_promise(stream)?;
            let ctx = self.new_object()?;
            self.set_str(ctx, "obj", obj, true)?;
            self.set_str(ctx, "promise", Val::from_cell(promise), true)?;
            self.set_str(ctx, "format", Val::number(f64::from(format as u8)), true)?;
            if let Some(ctx_cell) = ctx.cell {
                let on_ful = self.fetch_callback_fn(N_BODY_STREAM_CONSUMED, ctx_cell)?;
                let on_rej = self.fetch_callback_fn(N_BODY_STREAM_REJECTED, ctx_cell)?;
                let p_val = Val::from_cell(stream_p);
                let then_fn = self.get_str(p_val, "then")?;
                let _ = self.call_value(then_fn, p_val, &[on_ful, on_rej], CallMode::Call)?;
            }
            return Ok(Val::from_cell(promise));
        }

        match self.body_format_bytes(obj, Vec::new(), format) {
            Ok(val) => self.async_resolve_result(promise, val)?,
            Err(Fail::Throw(reason)) => self.async_reject_result(promise, reason)?,
            Err(fail) => return Err(fail),
        }
        Ok(Val::from_cell(promise))
    }

    fn body_on_stream_consumed(
        &mut self,
        callee: Val<'gc>,
        u8_val: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let ctx = self.fetch_callback_target(callee)?;
        let obj = self.get_str(ctx, "obj")?;
        let out_p = self.get_str(ctx, "promise")?;
        let fmt_num = self.number_property(ctx, "format")? as u8;
        let bytes = self.text_codec_buffer_source(u8_val)?;
        if let Some(p_cell) = out_p.cell {
            match self.body_format_bytes(obj, bytes, BodyFormat::from_u8(fmt_num)) {
                Ok(v) => self.async_resolve_result(p_cell, v)?,
                Err(Fail::Throw(err)) => self.async_reject_result(p_cell, err)?,
                Err(fail) => return Err(fail),
            }
        }
        Ok(Val::undef())
    }

    fn body_on_stream_rejected(
        &mut self,
        callee: Val<'gc>,
        err: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let ctx = self.fetch_callback_target(callee)?;
        let out_p = self.get_str(ctx, "promise")?;
        if let Some(p_cell) = out_p.cell {
            self.async_reject_result(p_cell, err)?;
        }
        Ok(Val::undef())
    }

    pub(crate) fn alloc_array_buffer(&mut self, bytes: Vec<u8>) -> Result<Val<'gc>, Fail<'gc>> {
        let len = bytes.len();
        let handle = self.insert_data_block(crate::buffer::DataBlock::owned(bytes))?;
        let proto = self.array_buffer_proto;
        let buffer = match self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_ARRAY_BUFFER);
            cell.set_proto(token.field(proto));
            cell.set_primitive_id(handle.raw());
            cell.set_length(len as f64);
            cell
        }) {
            Ok(cell) => cell,
            Err(fail) => {
                let _ = self.scope.remove_external::<crate::buffer::DataBlock>(
                    handle,
                    ExternalTypeTag::BACKING_STORE,
                );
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

    fn resolve_request_referrer(&mut self, raw: &str) -> Result<String, Fail<'gc>> {
        if raw.is_empty() {
            return Ok(String::new());
        }
        if raw.eq_ignore_ascii_case("about:client") {
            return Ok("about:client".to_owned());
        }
        let base = self.document_base_url()?;
        let parsed = ParsedUrl::parse_with_base(raw, base.as_ref())
            .map_err(|_| self.type_error(&format!("Invalid Request referrer '{raw}'")))?;
        if parsed.scheme() == "about" && parsed.serialize_path() == "client" {
            return Ok("about:client".to_owned());
        }
        let same_origin = base.as_ref().is_some_and(|b| b.origin() == parsed.origin());
        if !same_origin {
            return Ok("about:client".to_owned());
        }
        Ok(parsed.href())
    }

    #[allow(clippy::too_many_lines)]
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
        let mut has_init_headers = false;
        let mut mode = "cors".to_owned();
        let mut credentials = "same-origin".to_owned();
        let mut cache_mode = "default".to_owned();
        let mut redirect = "follow".to_owned();
        let mut referrer = "about:client".to_owned();
        let mut referrer_policy = String::new();
        let mut integrity = String::new();
        let mut keepalive = false;
        let mut is_reload_nav = false;
        let mut is_history_nav = false;
        let mut destination = String::new();
        let mut input_signal: Option<Val<'gc>> = None;
        let mut input_req_obj: Option<Val<'gc>> = None;
        let mut body_rep: Option<ExtractedBody<'gc>> = None;
        let mut body_from_input = false;

        if let Some(in_cell) = input.cell
            && self.scope.get(in_cell).map_err(fail_gc)?.primitive_id() == BRAND_REQUEST
        {
            let req_obj = Val::from_cell(in_cell);
            url = self.string_property(req_obj, "\0url")?;
            method = self.string_property(req_obj, "\0method")?;
            mode = self.string_property(req_obj, "\0mode")?;
            credentials = self.string_property(req_obj, "\0credentials")?;
            cache_mode = self.string_property(req_obj, "\0cache")?;
            redirect = self.string_property(req_obj, "\0redirect")?;
            referrer = self.string_property(req_obj, "\0referrer")?;
            referrer_policy = self.string_property(req_obj, "\0referrerPolicy")?;
            integrity = self.string_property(req_obj, "\0integrity")?;
            let ka_v = self.get_str(req_obj, "\0keepalive")?;
            keepalive = self.as_bool(ka_v) == Some(true);
            let rn_v = self.get_str(req_obj, "\0isReloadNavigation")?;
            is_reload_nav = self.as_bool(rn_v) == Some(true);
            let hn_v = self.get_str(req_obj, "\0isHistoryNavigation")?;
            is_history_nav = self.as_bool(hn_v) == Some(true);
            destination = self.string_property(req_obj, "\0destination")?;
            input_signal = Some(self.get_str(req_obj, "\0signal")?);
            if let Some(hc) = self.get_str(req_obj, "\0headers")?.cell {
                header_pairs = self.headers_load_pairs(hc)?;
            }
            if self.body_has_body(req_obj)? {
                body_from_input = true;
            }
            input_req_obj = Some(req_obj);
        } else {
            let raw_url = self.to_string(input)?;
            url = self.resolve_fetch_url(&raw_url)?;
            if let Ok(parsed) = ParsedUrl::parse(&url)
                && (!parsed.username().is_empty() || !parsed.password().is_empty())
            {
                return Err(self.type_error("Request URL cannot include credentials"));
            }
        }

        let mut has_duplex = false;
        let mut init_non_empty = false;
        let mut init_headers_val = Val::undef();

        if arg_count >= 2 && !self.is_nullish(init) {
            if !self.is_object(init)? {
                return Err(self.type_error("RequestInit must be an object"));
            }
            // Validate dictionary members cleanly.
            let win_v = self.get_str(init, "window")?;
            if !self.is_undefined(win_v) {
                init_non_empty = true;
                if !self.is_null(win_v) {
                    return Err(self.type_error("RequestInit.window must be null"));
                }
            }
            let mv = self.get_str(init, "method")?;
            if !self.is_undefined(mv) {
                init_non_empty = true;
                let raw_m = self.to_byte_string(mv)?;
                method = normalize_method(&raw_m)
                    .ok_or_else(|| self.type_error(&format!("Invalid request method '{raw_m}'")))?;
            }
            let hv = self.get_str(init, "headers")?;
            if !self.is_undefined(hv) {
                init_non_empty = true;
                has_init_headers = true;
                init_headers_val = hv;
            }
            let mode_v = self.get_str(init, "mode")?;
            if !self.is_undefined(mode_v) {
                init_non_empty = true;
                let s = self.to_string(mode_v)?;
                if s == "navigate" {
                    return Err(self.type_error("RequestInit.mode cannot be 'navigate'"));
                }
                if !matches!(s.as_str(), "cors" | "no-cors" | "same-origin") {
                    return Err(self.type_error(&format!("Invalid RequestInit.mode '{s}'")));
                }
                mode = s;
            }
            for (prop, target, allowed) in [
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
                    init_non_empty = true;
                    let s = self.to_string(pv)?;
                    if !allowed.contains(&s.as_str()) {
                        return Err(self.type_error(&format!("Invalid RequestInit.{prop} '{s}'")));
                    }
                    *target = s;
                }
            }
            let ref_v = self.get_str(init, "referrer")?;
            if !self.is_undefined(ref_v) {
                init_non_empty = true;
                let raw_ref = self.to_string(ref_v)?;
                referrer = self.resolve_request_referrer(&raw_ref)?;
            }
            let rp_v = self.get_str(init, "referrerPolicy")?;
            if !self.is_undefined(rp_v) {
                init_non_empty = true;
                let rp_s = self.to_string(rp_v)?;
                if !VALID_REFERRER_POLICIES.contains(&rp_s.as_str()) {
                    return Err(
                        self.type_error(&format!("Invalid RequestInit.referrerPolicy '{rp_s}'"))
                    );
                }
                referrer_policy = rp_s;
            }
            let int_v = self.get_str(init, "integrity")?;
            if !self.is_undefined(int_v) {
                init_non_empty = true;
                integrity = self.to_string(int_v)?;
            }
            let ka_v = self.get_str(init, "keepalive")?;
            if !self.is_undefined(ka_v) {
                init_non_empty = true;
                keepalive = self.to_boolean(ka_v)?;
            }
            let prio_v = self.get_str(init, "priority")?;
            if !self.is_undefined(prio_v) {
                init_non_empty = true;
                let ps = self.to_string(prio_v)?;
                if !matches!(ps.as_str(), "high" | "low" | "auto") {
                    return Err(self.type_error(&format!("Invalid RequestInit.priority '{ps}'")));
                }
            }
            let dup_v = self.get_str(init, "duplex")?;
            if !self.is_undefined(dup_v) {
                init_non_empty = true;
                let ds = self.to_string(dup_v)?;
                if ds != "half" {
                    return Err(self.type_error(&format!("Invalid RequestInit.duplex '{ds}'")));
                }
                has_duplex = true;
            }
            let sig_v = self.get_str(init, "signal")?;
            if !self.is_undefined(sig_v) {
                init_non_empty = true;
                if self.is_null(sig_v) {
                    input_signal = None;
                } else {
                    if !self.abort_value_is_signal(sig_v)? {
                        return Err(self.type_error("RequestInit.signal is not an AbortSignal"));
                    }
                    input_signal = Some(sig_v);
                }
            }
            let bv = self.get_str(init, "body")?;
            if !self.is_undefined(bv) {
                init_non_empty = true;
                if !self.is_null(bv) {
                    let (extracted, default_ct) = self.extract_body_init(bv)?;
                    if matches!(extracted, ExtractedBody::Stream(_)) {
                        if !has_duplex {
                            return Err(self.type_error(
                                "RequestInit.duplex: 'half' is required for ReadableStream body",
                            ));
                        }
                        if keepalive {
                            return Err(self.type_error(
                                "Request with ReadableStream body cannot set keepalive",
                            ));
                        }
                    }
                    body_rep = Some(extracted);
                    if let Some(ct) = default_ct {
                        if !has_init_headers
                            && !header_pairs.iter().any(|(k, _)| k == "content-type")
                        {
                            header_pairs.push(("content-type".to_owned(), ct));
                        } else if has_init_headers {
                            header_pairs.push(("\0default-ct".to_owned(), ct));
                        }
                    }
                }
            }
        }

        if init_non_empty {
            if mode == "navigate" {
                "same-origin".clone_into(&mut mode);
            }
            is_reload_nav = false;
            is_history_nav = false;
            destination.clear();
        }

        if cache_mode == "only-if-cached" && mode != "same-origin" {
            return Err(
                self.type_error("Request cache 'only-if-cached' requires 'same-origin' mode")
            );
        }

        // Fetch §5.4 checks usability only when inheriting the input body.
        if let Some(req_obj) = input_req_obj
            && body_from_input
            && body_rep.is_none()
        {
            if self.body_is_unusable(req_obj)? {
                return Err(self.type_error("Cannot construct Request from an unusable Request"));
            }
            let stream = self.get_str(req_obj, "\0stream")?;
            if self.is_readable_stream_value(stream)? {
                if keepalive {
                    return Err(self.type_error("Request with stream body cannot have keepalive"));
                }
                body_rep = Some(ExtractedBody::Stream(stream));
                self.set_str(stream, "\0disturbed", Val::bool(true), true)?;
            } else {
                body_rep = self
                    .read_stored_body_bytes(req_obj)?
                    .map(ExtractedBody::Bytes);
            }
            self.set_str(req_obj, "\0bodyUsed", Val::bool(true), true)?;
        }

        if matches!(method.as_str(), "GET" | "HEAD") && body_rep.is_some() {
            return Err(self.type_error("Request with GET/HEAD method cannot have body"));
        }

        if mode == "no-cors" {
            if !matches!(method.as_str(), "GET" | "HEAD" | "POST") {
                return Err(self.type_error(&format!(
                    "Method '{method}' is not allowed in 'no-cors' mode"
                )));
            }
            if !integrity.is_empty() {
                return Err(self.type_error("Integrity is not allowed in 'no-cors' mode"));
            }
        }

        let guard = if mode == "no-cors" {
            "request-no-cors"
        } else {
            "request"
        };
        let default_ct = header_pairs
            .iter()
            .find(|(k, _)| k == "\0default-ct")
            .map(|(_, v)| v.clone());
        header_pairs.retain(|(k, _)| k != "\0default-ct");

        let headers_obj = self.alloc_headers_with_guard(&[], guard)?;
        if let Some(hc) = headers_obj.cell {
            if has_init_headers {
                self.headers_fill(hc, init_headers_val)?;
            } else {
                for (k, v) in &header_pairs {
                    self.headers_mutate_pair(hc, k, v, false)?;
                }
            }
            if let Some(ct) = default_ct {
                let current = self.headers_load_pairs(hc)?;
                if !current.iter().any(|(k, _)| k == "content-type") {
                    self.headers_mutate_pair(hc, "content-type", &ct, false)?;
                }
            }
        }

        let signal = self.abort_mint_dependent_signal(input_signal)?;

        let proto = self.fetch_proto(KEY_REQUEST_PROTO)?;
        let cell = self.alloc_with(|token| {
            let mut c = JsCell::blank(KIND_ORDINARY);
            c.set_proto(token.field(proto));
            c.set_primitive_id(BRAND_REQUEST);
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
            ("\0referrerPolicy", referrer_policy.as_str()),
            ("\0integrity", integrity.as_str()),
            ("\0destination", destination.as_str()),
            ("\0duplex", "half"),
        ] {
            let sv = self.new_string(s)?;
            self.def_val(cell, &PKey::Str(k.into()), sv, true, false, true)?;
        }
        for (k, b) in [
            ("\0keepalive", keepalive),
            ("\0isReloadNavigation", is_reload_nav),
            ("\0isHistoryNavigation", is_history_nav),
        ] {
            self.def_val(cell, &PKey::Str(k.into()), Val::bool(b), true, false, true)?;
        }
        self.def_val(
            cell,
            &PKey::Str("\0headers".into()),
            headers_obj,
            false,
            false,
            true,
        )?;
        self.def_val(
            cell,
            &PKey::Str("\0signal".into()),
            signal,
            false,
            false,
            true,
        )?;
        self.attach_body_representation(cell, body_rep)?;
        Ok(Val::from_cell(cell))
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
        if self.body_is_unusable(obj)? {
            return Err(self.type_error("Cannot clone an unusable Request"));
        }
        let proto = self.fetch_proto(KEY_REQUEST_PROTO)?;
        let cloned = self.alloc_with(|token| {
            let mut c = JsCell::blank(KIND_ORDINARY);
            c.set_proto(token.field(proto));
            c.set_primitive_id(BRAND_REQUEST);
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
            "\0referrerPolicy",
            "\0integrity",
            "\0destination",
            "\0duplex",
            "\0keepalive",
            "\0isReloadNavigation",
            "\0isHistoryNavigation",
        ] {
            let v = self.get_str(obj, k)?;
            self.def_val(cloned, &PKey::Str(k.into()), v, true, false, true)?;
        }
        let src_signal = self.get_str(obj, "\0signal")?;
        let cloned_signal = self.abort_mint_dependent_signal(Some(src_signal))?;
        self.def_val(
            cloned,
            &PKey::Str("\0signal".into()),
            cloned_signal,
            false,
            false,
            true,
        )?;
        let (pairs, guard) = if let Some(hc) = self.get_str(obj, "\0headers")?.cell {
            (self.headers_load_pairs(hc)?, self.headers_guard(hc)?)
        } else {
            (Vec::new(), "request".to_owned())
        };
        let headers_copy = self.alloc_headers_with_guard(&pairs, &guard)?;
        self.def_val(
            cloned,
            &PKey::Str("\0headers".into()),
            headers_copy,
            false,
            false,
            true,
        )?;
        let body = self.body_extract_for_clone(obj)?;
        self.attach_body_representation(cloned, body)?;
        Ok(Val::from_cell(cloned))
    }

    // --- Response (WHATWG Fetch §5.5) ---

    #[allow(clippy::too_many_arguments)]
    fn alloc_response_with_guard(
        &mut self,
        resp_type: &str,
        url: &str,
        redirected: bool,
        status: u16,
        status_text: &str,
        headers: &[(String, String)],
        guard: &str,
        body: Option<ExtractedBody<'gc>>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let headers_obj = self.alloc_headers_with_guard(headers, guard)?;
        let proto = self.fetch_proto(KEY_RESPONSE_PROTO)?;
        let cell = self.alloc_with(|token| {
            let mut c = JsCell::blank(KIND_ORDINARY);
            c.set_proto(token.field(proto));
            c.set_primitive_id(BRAND_RESPONSE);
            c
        })?;
        let type_v = self.new_string(resp_type)?;
        let url_v = self.new_string(url)?;
        let st_v = self.new_string(status_text)?;
        self.def_val(
            cell,
            &PKey::Str("\0type".into()),
            type_v,
            false,
            false,
            true,
        )?;
        self.def_val(cell, &PKey::Str("\0url".into()), url_v, false, false, true)?;
        self.def_val(
            cell,
            &PKey::Str("\0redirected".into()),
            Val::bool(redirected),
            false,
            false,
            true,
        )?;
        self.def_val(
            cell,
            &PKey::Str("\0status".into()),
            Val::number(f64::from(status)),
            false,
            false,
            true,
        )?;
        self.def_val(
            cell,
            &PKey::Str("\0statusText".into()),
            st_v,
            false,
            false,
            true,
        )?;
        self.def_val(
            cell,
            &PKey::Str("\0headers".into()),
            headers_obj,
            false,
            false,
            true,
        )?;
        self.attach_body_representation(cell, body)?;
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
                let s = self.to_byte_string(stv)?;
                // RFC 9110 reason-phrase: *( HTAB / SP / VCHAR / obs-text )
                if s.bytes().any(|b| (b < 0x20 && b != 0x09) || b == 0x7F) {
                    return Err(self.type_error("Invalid Response statusText"));
                }
                status_text = s;
            }
            let hv = self.get_str(init, "headers")?;
            if !self.is_undefined(hv) {
                let h_obj = self.alloc_headers_with_guard(&[], "response")?;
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
            if matches!(status, 101 | 204 | 205 | 304) {
                return Err(self.type_error("Response with null body status cannot have a body"));
            }
            let (extracted, default_ct) = self.extract_body_init(body_arg)?;
            if let Some(ct) = default_ct
                && !headers.iter().any(|(k, _)| k == "content-type")
            {
                headers.push(("content-type".to_owned(), ct));
            }
            Some(extracted)
        };
        let resp = self.alloc_response_with_guard(
            "default",
            "",
            false,
            status,
            &status_text,
            &headers,
            "response",
            body,
        )?;
        apply_new_target(self, resp, new_target)
    }

    fn response_error_static(&mut self) -> Result<Val<'gc>, Fail<'gc>> {
        self.alloc_response_with_guard("error", "", false, 0, "", &[], "immutable", None)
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
            if !n.is_finite() { 0 } else { n.trunc() as u16 }
        };
        if !matches!(status, 301 | 302 | 303 | 307 | 308) {
            return Err(self.range_error("Invalid redirect status code"));
        }
        self.alloc_response_with_guard(
            "default",
            "",
            false,
            status,
            "",
            &[("location".to_owned(), resolved)],
            "immutable",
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
        self.alloc_response_with_guard(
            "default",
            "",
            false,
            status,
            &status_text,
            &headers,
            "response",
            Some(ExtractedBody::Bytes(json_text.into_bytes())),
        )
    }

    fn response_clone(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.fetch_branded_cell(this, BRAND_RESPONSE)?;
        let obj = Val::from_cell(cell);
        if self.body_is_unusable(obj)? {
            return Err(self.type_error("Cannot clone an unusable Response"));
        }
        let resp_type = self.string_property(obj, "\0type")?;
        let url = self.string_property(obj, "\0url")?;
        let value = self.get_str(obj, "\0redirected")?;
        let redirected = self.as_bool(value) == Some(true);
        let status = self.number_property(obj, "\0status")? as u16;
        let status_text = self.string_property(obj, "\0statusText")?;
        let (pairs, guard) = if let Some(hc) = self.get_str(obj, "\0headers")?.cell {
            (self.headers_load_pairs(hc)?, self.headers_guard(hc)?)
        } else {
            (Vec::new(), "response".to_owned())
        };
        let body = self.body_extract_for_clone(obj)?;
        let cloned = self.alloc_response_with_guard(
            &resp_type,
            &url,
            redirected,
            status,
            &status_text,
            &pairs,
            &guard,
            body,
        )?;
        let abort_reason = self.get_str(obj, "\0abortReason")?;
        if !self.is_undefined(abort_reason) {
            self.set_str(cloned, "\0abortReason", abort_reason, true)?;
        }
        Ok(cloned)
    }

    // --- fetch(input, init?) (WHATWG Fetch §§4 & 5.6) ---

    /// Spec: W3C Beacon §3.1, WHATWG Fetch §4.6 (keepalive body budget).
    pub(super) fn navigator_send_beacon(
        &mut self,
        url_arg: Val<'gc>,
        data_arg: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if arg_count == 0 {
            return Err(self.type_error("sendBeacon requires a URL"));
        }
        let raw = self.to_string(url_arg)?;
        let url = self.resolve_fetch_url(&raw)?;
        if !url.starts_with("https:") && !url.starts_with("http:") {
            return Err(self.type_error("sendBeacon requires an HTTP(S) URL"));
        }
        let init = Val::from_cell(self.alloc_with(|_| JsCell::blank(KIND_ORDINARY))?);
        let mut mode = "no-cors";
        if !self.is_nullish(data_arg) {
            let (bytes, content_type) = self.extract_body_bytes_sync(data_arg)?;
            if self
                .pending_fetches
                .keepalive_bytes
                .saturating_add(bytes.len())
                > KEEPALIVE_BYTE_BUDGET
            {
                return Ok(Val::bool(false));
            }
            let body = self.text_codec_new_uint8_array(bytes)?;
            self.set_str(init, "body", body, true)?;
            if let Some(mime) = content_type {
                if !is_cors_safelisted_request_header("content-type", &mime) {
                    mode = "cors";
                }
                let headers = Val::from_cell(self.alloc_with(|_| JsCell::blank(KIND_ORDINARY))?);
                let value = self.new_string(&mime)?;
                self.set_str(headers, "content-type", value, true)?;
                self.set_str(init, "headers", headers, true)?;
            }
        }
        if self.fetch_host.is_none() {
            return Ok(Val::bool(false));
        }
        for (key, value) in [
            ("method", "POST"),
            ("mode", mode),
            ("credentials", "include"),
        ] {
            let value = self.new_string(value)?;
            self.set_str(init, key, value, true)?;
        }
        self.set_str(init, "keepalive", Val::bool(true), true)?;
        let input = self.new_string(&url)?;
        let req = self.request_build(input, init, 2)?;
        let promise = self.new_async_promise()?;
        self.queue_fetch(req, promise)?;
        Ok(Val::bool(true))
    }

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

        self.queue_fetch(req, promise)
    }

    fn queue_fetch(
        &mut self,
        req: Val<'gc>,
        promise: Gc<'gc, JsCell>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let signal = self.get_str(req, "\0signal")?;
        if !self.is_nullish(signal) && self.abort_value_aborted(signal)? {
            let reason = self.get_str(signal, "reason")?;
            self.fetch_abort_request_body(req, reason)?;
            self.async_reject_result(promise, reason)?;
            return Ok(Val::from_cell(promise));
        }

        let keepalive_val = self.get_str(req, "\0keepalive")?;
        let keepalive = self.as_bool(keepalive_val) == Some(true);
        let reserved = if keepalive {
            let len = self.read_stored_body_bytes(req)?.map_or(0, |b| b.len());
            if self.pending_fetches.keepalive_bytes.saturating_add(len) > KEEPALIVE_BYTE_BUDGET {
                let err = self.make_type_error_val("Keepalive body quota exceeded")?;
                self.async_reject_result(promise, err)?;
                return Ok(Val::from_cell(promise));
            }
            self.pending_fetches.keepalive_bytes =
                self.pending_fetches.keepalive_bytes.saturating_add(len);
            len
        } else {
            0
        };

        // Context object tracking in-flight fetch & future Response for AbortSignal.
        let task = self.new_object()?;
        self.set_str(task, "req", req, true)?;
        self.set_str(task, "promise", Val::from_cell(promise), true)?;
        self.set_str(task, "aborted", Val::bool(false), true)?;
        self.set_str(task, "response", Val::undef(), true)?;
        self.set_str(
            task,
            "\0keepaliveReserved",
            Val::number(reserved as f64),
            true,
        )?;

        if let Some(task_cell) = task.cell {
            if !self.is_nullish(signal) {
                let abort_cb = self.fetch_callback_fn(N_FETCH_ABORT_FIRED, task_cell)?;
                self.abort_register_algorithm(signal, abort_cb)?;
            }

            // If Request carries a ReadableStream body, drain it first; otherwise
            // schedule the network fetch on the microtask queue so synchronous
            // `controller.abort()` immediately after `fetch()` cancels cleanly.
            let req_stream = self.get_str(req, "\0stream")?;
            if self.is_readable_stream_value(req_stream)? {
                self.set_str(req, "\0bodyUsed", Val::bool(true), true)?;
                let body_p = self.readable_stream_consume_bytes_promise(req_stream)?;
                let on_ready = self.fetch_callback_fn(N_FETCH_REQ_BODY_READY, task_cell)?;
                let on_fail = self.fetch_callback_fn(N_FETCH_REQ_BODY_FAILED, task_cell)?;
                let bp_val = Val::from_cell(body_p);
                let then_fn = self.get_str(bp_val, "then")?;
                let _ = self.call_value(then_fn, bp_val, &[on_ready, on_fail], CallMode::Call)?;
            } else {
                if self.body_has_body(req)? {
                    self.set_str(req, "\0bodyUsed", Val::bool(true), true)?;
                }
                let run_cb = self.fetch_callback_fn(N_FETCH_TASK_RUN, task_cell)?;
                let ctor = Val::from_cell(self.promise_ctor);
                let resolve_fn = self.get_str(ctor, "resolve")?;
                let tick = self.call_value(resolve_fn, ctor, &[Val::undef()], CallMode::Call)?;
                let then_fn = self.get_str(tick, "then")?;
                let _ = self.call_value(then_fn, tick, &[run_cb], CallMode::Call)?;
            }
        }

        Ok(Val::from_cell(promise))
    }

    fn fetch_abort_request_body(
        &mut self,
        req: Val<'gc>,
        reason: Val<'gc>,
    ) -> Result<(), Fail<'gc>> {
        self.set_str(req, "\0abortReason", reason, true)?;
        let req_stream = self.get_str(req, "\0stream")?;
        if self.is_readable_stream_value(req_stream)? {
            let _ = self.readable_stream_error_now(req_stream, reason);
        }
        Ok(())
    }

    fn fetch_on_abort_fired(&mut self, callee: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let task = self.fetch_callback_target(callee)?;
        let already = self.get_str(task, "aborted")?;
        if self.as_bool(already) == Some(true) {
            return Ok(Val::undef());
        }
        self.set_str(task, "aborted", Val::bool(true), true)?;
        self.release_task_keepalive(task)?;
        let fid_val = self.get_str(task, "\0fetchId")?;
        if let Some(id_num) = self.as_number(fid_val)
            && id_num.is_finite()
            && id_num >= 0.0
        {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let id = FetchId(id_num as u64);
            self.set_str(task, "\0fetchId", Val::undef(), true)?;
            self.cancel_pending_fetch(id)?;
        }
        let req = self.get_str(task, "req")?;
        let signal = self.get_str(req, "\0signal")?;
        let reason = if self.is_nullish(signal) {
            self.dom_exception_value("AbortError", "The operation was aborted.")?
        } else {
            self.get_str(signal, "reason")?
        };
        self.fetch_abort_request_body(req, reason)?;

        let resp = self.get_str(task, "response")?;
        if !self.is_undefined(resp) {
            self.set_str(resp, "\0abortReason", reason, true)?;
            let resp_stream = self.get_str(resp, "\0stream")?;
            if self.is_readable_stream_value(resp_stream)? {
                self.readable_stream_error_now(resp_stream, reason)?;
            }
        }
        let p = self.get_str(task, "promise")?;
        if let Some(p_cell) = p.cell {
            self.async_reject_result(p_cell, reason)?;
        }
        Ok(Val::undef())
    }

    fn fetch_on_req_body_ready(
        &mut self,
        callee: Val<'gc>,
        u8_val: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let task = self.fetch_callback_target(callee)?;
        let req = self.get_str(task, "req")?;
        self.set_str(req, "\0body", u8_val, true)?;
        self.set_str(req, "\0stream", Val::undef(), true)?;
        self.fetch_on_task_run(callee)
    }

    fn fetch_on_req_body_failed(
        &mut self,
        callee: Val<'gc>,
        err: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let task = self.fetch_callback_target(callee)?;
        let p = self.get_str(task, "promise")?;
        if let Some(p_cell) = p.cell {
            self.async_reject_result(p_cell, err)?;
        }
        Ok(Val::undef())
    }

    #[allow(clippy::too_many_lines)]
    fn fetch_on_task_run(&mut self, callee: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let task = self.fetch_callback_target(callee)?;
        let reserved = self.release_task_keepalive(task)?;
        let aborted = self.get_str(task, "aborted")?;
        if self.as_bool(aborted) == Some(true) {
            return Ok(Val::undef());
        }
        let req = self.get_str(task, "req")?;
        let Some(promise) = self.get_str(task, "promise")?.cell else {
            return Ok(Val::undef());
        };

        let params = FetchNetworkParams {
            url: self.string_property(req, "\0url")?,
            method: self.string_property(req, "\0method")?,
            mode: self.string_property(req, "\0mode")?,
            credentials: self.string_property(req, "\0credentials")?,
            redirect: self.string_property(req, "\0redirect")?,
            headers: if let Some(hc) = self.get_str(req, "\0headers")?.cell {
                self.headers_load_pairs(hc)?
            } else {
                Vec::new()
            },
            body: self.read_stored_body_bytes(req)?.unwrap_or_default(),
            reject_url_credentials: true,
        };
        let keepalive_val = self.get_str(req, "\0keepalive")?;
        let keepalive = self.as_bool(keepalive_val) == Some(true);
        let can_async = self.fetch_host.as_ref().is_some_and(|h| h.supports_async())
            && (params.url.starts_with("http:") || params.url.starts_with("https:"));
        if can_async {
            let reserve = if keepalive {
                reserved.max(params.body.len())
            } else {
                0
            };
            if keepalive
                && self.pending_fetches.keepalive_bytes.saturating_add(reserve)
                    > KEEPALIVE_BYTE_BUDGET
            {
                let err = self.make_type_error_val("Keepalive body quota exceeded")?;
                self.async_reject_result(promise, err)?;
                return Ok(Val::undef());
            }
            return self.start_async_fetch(task, promise, params, keepalive, reserve);
        }
        let head_request = params.method == "HEAD";
        let outcome = self.run_fetch_network(params)?;
        match outcome {
            FetchNetworkOutcome::OpaqueRedirect { url } => {
                let js_resp = self.alloc_response_with_guard(
                    "opaqueredirect",
                    &url,
                    false,
                    0,
                    "",
                    &[],
                    "response",
                    None,
                )?;
                self.set_str(task, "response", js_resp, true)?;
                self.async_resolve_result(promise, js_resp)?;
            }
            FetchNetworkOutcome::Opaque => {
                let js_resp = self.alloc_response_with_guard(
                    "opaque",
                    "",
                    false,
                    0,
                    "",
                    &[],
                    "response",
                    None,
                )?;
                self.set_str(task, "response", js_resp, true)?;
                self.async_resolve_result(promise, js_resp)?;
            }
            FetchNetworkOutcome::Response {
                resp_type,
                final_url,
                redirected,
                status,
                status_text,
                headers,
                body,
            } => {
                let body_opt = if head_request || matches!(status, 101 | 204 | 205 | 304) {
                    None
                } else {
                    Some(ExtractedBody::Bytes(body))
                };
                let js_resp = self.alloc_response_with_guard(
                    resp_type,
                    &final_url,
                    redirected,
                    status,
                    &status_text,
                    &headers,
                    "response",
                    body_opt,
                )?;
                self.set_str(task, "response", js_resp, true)?;
                self.async_resolve_result(promise, js_resp)?;
            }
            FetchNetworkOutcome::Error(msg) => {
                let err = self.make_type_error_val(&msg)?;
                self.async_reject_result(promise, err)?;
            }
        }
        Ok(Val::undef())
    }

    fn release_task_keepalive(&mut self, task: Val<'gc>) -> Result<usize, Fail<'gc>> {
        let val = self.get_str(task, "\0keepaliveReserved")?;
        let reserved = self
            .as_number(val)
            .filter(|n| n.is_finite() && *n > 0.0)
            .map_or(0, |n| {
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                {
                    n as usize
                }
            });
        if reserved > 0 {
            self.set_str(task, "\0keepaliveReserved", Val::number(0.0), true)?;
            self.pending_fetches.keepalive_bytes = self
                .pending_fetches
                .keepalive_bytes
                .saturating_sub(reserved);
        }
        Ok(reserved)
    }

    fn pending_fetches_table(&mut self) -> Result<Val<'gc>, Fail<'gc>> {
        let cache = self.dom_cache_value()?;
        let existing = self.get_str(cache, KEY_PENDING_FETCHES)?;
        if existing.cell.is_some() {
            return Ok(existing);
        }
        let table = self.new_object()?;
        self.set_str(cache, KEY_PENDING_FETCHES, table, true)?;
        Ok(table)
    }

    fn store_pending_task(&mut self, id: FetchId, task: Val<'gc>) -> Result<(), Fail<'gc>> {
        let table = self.pending_fetches_table()?;
        let key = id.0.to_string();
        self.set_str(table, &key, task, true)?;
        self.set_str(task, "\0fetchId", Val::number(id.0 as f64), true)
    }

    fn take_pending_task(&mut self, id: FetchId) -> Result<Option<Val<'gc>>, Fail<'gc>> {
        let table = self.pending_fetches_table()?;
        let key = id.0.to_string();
        let val = self.get_str(table, &key)?;
        if val.cell.is_some() {
            self.set_str(table, &key, Val::undef(), true)?;
            Ok(Some(val))
        } else {
            Ok(None)
        }
    }

    fn cancel_pending_fetch(&mut self, id: FetchId) -> Result<(), Fail<'gc>> {
        self.pending_fetches.remove(id);
        let _ = self.take_pending_task(id)?;
        if let Some(host) = self.fetch_host.as_mut() {
            host.cancel(id);
        }
        Ok(())
    }

    pub(crate) fn cancel_xhr_fetch(&mut self, key: &str) -> Result<(), Fail<'gc>> {
        if let Some(id) = self.pending_fetches.find_xhr(key) {
            self.cancel_pending_fetch(id)?;
        }
        Ok(())
    }

    fn start_host_request(
        &mut self,
        req: &HostFetchRequest,
        keepalive: bool,
    ) -> Result<FetchId, String> {
        let Some(mut fetch_host) = self.fetch_host.take() else {
            return Err("network host unavailable".to_owned());
        };
        let res = fetch_host.start_with_keepalive(req, keepalive);
        self.fetch_host = Some(fetch_host);
        res
    }

    fn initial_hop_state(
        &mut self,
        params: FetchNetworkParams,
        keepalive: bool,
    ) -> Result<FetchHopState, Fail<'gc>> {
        let base_parsed = self.document_base_url()?;
        let doc_origin = base_parsed.as_ref().map(ParsedUrl::origin);
        let doc_origin_serialized = doc_origin
            .as_ref()
            .map(|o| o.serialize())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "null".to_owned());
        Ok(FetchHopState {
            url: params.url,
            method: params.method,
            mode: params.mode,
            credentials: params.credentials,
            redirect: params.redirect,
            headers: params.headers,
            body: params.body,
            reject_url_credentials: params.reject_url_credentials,
            doc_origin,
            doc_origin_serialized,
            redirects: 0,
            crossed_origin: false,
            is_same_origin: false,
            with_cors_credentials: false,
            wire_credentials: "omit",
            keepalive,
        })
    }

    fn start_async_fetch(
        &mut self,
        task: Val<'gc>,
        promise: Gc<'gc, JsCell>,
        params: FetchNetworkParams,
        keepalive: bool,
        keepalive_reserved: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let hop = self.initial_hop_state(params, keepalive)?;
        match self.start_hop_op(PendingOpOwner::Fetch, hop, keepalive_reserved)? {
            Ok(id) => {
                self.store_pending_task(id, task)?;
            }
            Err(msg) => {
                let err = self.make_type_error_val(&msg)?;
                self.async_reject_result(promise, err)?;
            }
        }
        Ok(Val::undef())
    }

    pub(crate) fn start_async_xhr_hop(
        &mut self,
        key: String,
        send_gen: f64,
        has_body: bool,
        req_len: f64,
        params: FetchNetworkParams,
    ) -> Result<Result<FetchId, String>, Fail<'gc>> {
        let hop = self.initial_hop_state(params, false)?;
        let owner = PendingOpOwner::Xhr {
            key,
            send_gen,
            has_body,
            req_len,
            head_sent: false,
            resp_body: Vec::new(),
            expected_total: 0.0,
        };
        self.start_hop_op(owner, hop, 0)
    }

    fn start_hop_op(
        &mut self,
        owner: PendingOpOwner,
        hop: FetchHopState,
        keepalive_reserved: usize,
    ) -> Result<Result<FetchId, String>, Fail<'gc>> {
        match prepare_fetch_hop(hop) {
            HopPlan::Error(msg) => Ok(Err(format!("Failed to fetch: {msg}"))),
            HopPlan::Send { hop, host_req } => {
                match self.start_host_request(&host_req, hop.keepalive) {
                    Ok(id) => {
                        self.pending_fetches.keepalive_bytes = self
                            .pending_fetches
                            .keepalive_bytes
                            .saturating_add(keepalive_reserved);
                        self.pending_fetches.ops.insert(
                            id,
                            PendingFetchOp {
                                owner,
                                hop,
                                last_req: host_req,
                                preflight_unsafe_headers: None,
                                preflight_head: None,
                                keepalive_reserved,
                                head_resolved: false,
                            },
                        );
                        Ok(Ok(id))
                    }
                    Err(msg) => Ok(Err(format!("Failed to fetch: {msg}"))),
                }
            }
            HopPlan::Preflight {
                hop,
                pre_req,
                host_req,
                unsafe_headers,
            } => match self.start_host_request(&pre_req, false) {
                Ok(id) => {
                    self.pending_fetches.keepalive_bytes = self
                        .pending_fetches
                        .keepalive_bytes
                        .saturating_add(keepalive_reserved);
                    self.pending_fetches.ops.insert(
                        id,
                        PendingFetchOp {
                            owner,
                            hop,
                            last_req: host_req,
                            preflight_unsafe_headers: Some(unsafe_headers),
                            preflight_head: None,
                            keepalive_reserved,
                            head_resolved: false,
                        },
                    );
                    Ok(Ok(id))
                }
                Err(_) => Ok(Err("Failed to fetch: CORS preflight failed".to_owned())),
            },
        }
    }

    /// Returns `bytes` of delivery credit to the async fetch stream `ctrl`
    /// belongs to, if it is a live fetch body. Bytes are credited as the
    /// consumer reads them, so an unread stream stops the producer instead of
    /// buffering the whole body.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    pub(crate) fn credit_fetch_stream(
        &mut self,
        ctrl: Val<'gc>,
        bytes: usize,
    ) -> Result<(), Fail<'gc>> {
        if bytes == 0 {
            return Ok(());
        }
        let tag = self.number_property(ctrl, "\0creditFetch")?;
        if !tag.is_finite() || tag < 1.0 {
            return Ok(());
        }
        let raw = (tag - 1.0) as u64;
        if let Some(host) = self.fetch_host.as_mut() {
            host.credit(FetchId(raw), bytes);
        }
        Ok(())
    }

    /// Dispatches ready asynchronous network events for all pending `fetch()` and `XMLHttpRequest` ops.
    pub(crate) fn dispatch_fetch_events(
        &mut self,
        events: Vec<(FetchId, FetchEvent)>,
    ) -> Result<usize, Fail<'gc>> {
        let count = events.len();
        for (id, event) in events {
            self.dispatch_fetch_event(id, event)?;
        }
        Ok(count)
    }

    fn dispatch_fetch_event(&mut self, id: FetchId, event: FetchEvent) -> Result<(), Fail<'gc>> {
        let Some(op) = self.pending_fetches.ops.remove(&id) else {
            return Ok(());
        };
        if op.preflight_unsafe_headers.is_some() {
            return self.handle_preflight_event(id, op, event);
        }
        match op.owner.clone() {
            PendingOpOwner::Fetch => self.handle_async_fetch_event(id, op, event),
            PendingOpOwner::Xhr { .. } => self.handle_async_xhr_event(id, op, event),
        }
    }

    fn handle_preflight_event(
        &mut self,
        id: FetchId,
        mut op: PendingFetchOp,
        event: FetchEvent,
    ) -> Result<(), Fail<'gc>> {
        match event {
            FetchEvent::Head(head) => {
                op.preflight_head = Some(head);
                self.pending_fetches.ops.insert(id, op);
            }
            // A preflight's body is discarded, which consumes it.
            FetchEvent::Data(chunk) => {
                if let Some(host) = self.fetch_host.as_mut() {
                    host.credit(id, chunk.len());
                }
                self.pending_fetches.ops.insert(id, op);
            }
            FetchEvent::End => {
                let unsafe_headers = op.preflight_unsafe_headers.take().unwrap_or_default();
                let ok = op.preflight_head.as_ref().is_some_and(|head| {
                    verify_cors_preflight(
                        head.status,
                        head.redirected,
                        &head.headers,
                        &op.hop.doc_origin_serialized,
                        op.hop.with_cors_credentials,
                        &op.hop.method,
                        &unsafe_headers,
                    )
                });
                if !ok {
                    self.finish_op_failure(id, op, "CORS preflight rejected by server")?;
                    return Ok(());
                }
                let task_opt = self.take_pending_task(id)?;
                let reserve = op.keepalive_reserved;
                let keepalive = op.hop.keepalive;
                let main_req = op.last_req.clone();
                match self.start_host_request(&main_req, keepalive) {
                    Ok(new_id) => {
                        op.preflight_head = None;
                        self.pending_fetches.ops.insert(new_id, op);
                        if let Some(task) = task_opt {
                            self.store_pending_task(new_id, task)?;
                        }
                    }
                    Err(msg) => {
                        self.pending_fetches.keepalive_bytes =
                            self.pending_fetches.keepalive_bytes.saturating_sub(reserve);
                        if let Some(task) = task_opt {
                            self.reject_fetch_task(task, &format!("Failed to fetch: {msg}"))?;
                        } else if let PendingOpOwner::Xhr { key, send_gen, .. } = op.owner {
                            self.xhr_on_net_failed(&key, send_gen)?;
                        }
                    }
                }
            }
            FetchEvent::Failed(_) => {
                self.finish_op_failure(id, op, "CORS preflight failed")?;
            }
        }
        Ok(())
    }

    fn finish_op_failure(
        &mut self,
        id: FetchId,
        op: PendingFetchOp,
        msg: &str,
    ) -> Result<(), Fail<'gc>> {
        self.pending_fetches.keepalive_bytes = self
            .pending_fetches
            .keepalive_bytes
            .saturating_sub(op.keepalive_reserved);
        let task_opt = self.take_pending_task(id)?;
        match op.owner {
            PendingOpOwner::Fetch => {
                if let Some(task) = task_opt {
                    let resp = self.get_str(task, "response")?;
                    let err = self.make_type_error_val(&format!("Failed to fetch: {msg}"))?;
                    if !self.is_undefined(resp) {
                        let stream = self.get_str(task, "\0stream")?;
                        if self.is_readable_stream_value(stream)?
                            && self.string_property(stream, "\0state")? == "readable"
                        {
                            self.readable_stream_error_now(stream, err)?;
                        }
                    } else {
                        let p = self.get_str(task, "promise")?;
                        if let Some(p_cell) = p.cell {
                            self.async_reject_result(p_cell, err)?;
                        }
                    }
                }
            }
            PendingOpOwner::Xhr { key, send_gen, .. } => {
                self.xhr_on_net_failed(&key, send_gen)?;
            }
        }
        Ok(())
    }

    fn reject_fetch_task(&mut self, task: Val<'gc>, msg: &str) -> Result<(), Fail<'gc>> {
        let p = self.get_str(task, "promise")?;
        if let Some(p_cell) = p.cell {
            let err = self.make_type_error_val(msg)?;
            self.async_reject_result(p_cell, err)?;
        }
        Ok(())
    }

    fn handle_async_fetch_event(
        &mut self,
        id: FetchId,
        mut op: PendingFetchOp,
        event: FetchEvent,
    ) -> Result<(), Fail<'gc>> {
        let table = self.pending_fetches_table()?;
        let id_key = id.0.to_string();
        let task = self.get_str(table, &id_key)?;
        let aborted = task.cell.is_none() || {
            let v = self.get_str(task, "aborted")?;
            self.as_bool(v) == Some(true)
        };
        if aborted {
            self.pending_fetches.keepalive_bytes = self
                .pending_fetches
                .keepalive_bytes
                .saturating_sub(op.keepalive_reserved);
            let _ = self.take_pending_task(id)?;
            if let Some(host) = self.fetch_host.as_mut() {
                host.cancel(id);
            }
            return Ok(());
        }
        match event {
            FetchEvent::Head(head) => match evaluate_fetch_head(&op.hop, &op.last_req, &head) {
                HeadDecision::Redirect { next_hop } => {
                    if let Some(host) = self.fetch_host.as_mut() {
                        host.cancel(id);
                    }
                    let task_opt = self.take_pending_task(id)?;
                    let reserve = op.keepalive_reserved;
                    self.pending_fetches.keepalive_bytes =
                        self.pending_fetches.keepalive_bytes.saturating_sub(reserve);
                    match self.start_hop_op(PendingOpOwner::Fetch, next_hop, reserve)? {
                        Ok(new_id) => {
                            if let Some(t) = task_opt {
                                self.store_pending_task(new_id, t)?;
                            }
                        }
                        Err(msg) => {
                            if let Some(t) = task_opt {
                                self.reject_fetch_task(t, &msg)?;
                            }
                        }
                    }
                }
                HeadDecision::OpaqueRedirect { url } => {
                    if let Some(host) = self.fetch_host.as_mut() {
                        host.cancel(id);
                    }
                    let js_resp = self.alloc_response_with_guard(
                        "opaqueredirect",
                        &url,
                        false,
                        0,
                        "",
                        &[],
                        "response",
                        None,
                    )?;
                    self.resolve_async_fetch_response(id, op, task, js_resp, true)?;
                }
                HeadDecision::Opaque => {
                    if let Some(host) = self.fetch_host.as_mut() {
                        host.cancel(id);
                    }
                    let js_resp = self.alloc_response_with_guard(
                        "opaque",
                        "",
                        false,
                        0,
                        "",
                        &[],
                        "response",
                        None,
                    )?;
                    self.resolve_async_fetch_response(id, op, task, js_resp, true)?;
                }
                HeadDecision::Response {
                    resp_type,
                    final_url,
                    redirected,
                    status,
                    status_text,
                    headers,
                    suppress_body,
                } => {
                    if suppress_body {
                        let js_resp = self.alloc_response_with_guard(
                            resp_type,
                            &final_url,
                            redirected,
                            status,
                            &status_text,
                            &headers,
                            "response",
                            None,
                        )?;
                        self.resolve_async_fetch_response(id, op, task, js_resp, false)?;
                    } else {
                        let (stream, ctrl) = self.alloc_blank_readable_stream(1.0)?;
                        self.set_str(ctrl, "\0started", Val::bool(true), true)?;
                        let credit_tag = id.0 as f64 + 1.0;
                        self.set_str(ctrl, "\0creditFetch", Val::number(credit_tag), true)?;
                        let js_resp = self.alloc_response_with_guard(
                            resp_type,
                            &final_url,
                            redirected,
                            status,
                            &status_text,
                            &headers,
                            "response",
                            Some(ExtractedBody::Stream(stream)),
                        )?;
                        self.set_str(task, "\0stream", stream, true)?;
                        self.set_str(task, "\0streamCtrl", ctrl, true)?;
                        op.head_resolved = true;
                        self.resolve_async_fetch_response(id, op, task, js_resp, false)?;
                    }
                }
                HeadDecision::Error(msg) => {
                    if let Some(host) = self.fetch_host.as_mut() {
                        host.cancel(id);
                    }
                    self.finish_op_failure(id, op, &msg)?;
                }
            },
            FetchEvent::Data(chunk) => {
                // A chunk enqueued for a reader is credited when that reader
                // takes it; a chunk nobody keeps is credited at once.
                let chunk_len = chunk.len();
                let mut enqueued = false;
                if chunk_len > 0 && op.head_resolved {
                    let stream = self.get_str(task, "\0stream")?;
                    let ctrl = self.get_str(task, "\0streamCtrl")?;
                    if self.is_readable_stream_value(stream)?
                        && self.string_property(stream, "\0state")? == "readable"
                    {
                        let u8_chunk = self.text_codec_new_uint8_array(chunk)?;
                        match self.rs_ctrl_enqueue_with_credit(ctrl, u8_chunk, chunk_len) {
                            Ok(_) => enqueued = true,
                            Err(err) => {
                                if let Some(host) = self.fetch_host.as_mut() {
                                    host.credit(id, chunk_len);
                                }
                                return Err(err);
                            }
                        }
                    }
                }
                if !enqueued
                    && chunk_len > 0
                    && let Some(host) = self.fetch_host.as_mut()
                {
                    host.credit(id, chunk_len);
                }
                self.pending_fetches.ops.insert(id, op);
            }
            FetchEvent::End => {
                if op.head_resolved {
                    let stream = self.get_str(task, "\0stream")?;
                    let ctrl = self.get_str(task, "\0streamCtrl")?;
                    if self.is_readable_stream_value(stream)?
                        && self.string_property(stream, "\0state")? == "readable"
                    {
                        let _ = self.rs_ctrl_close(ctrl)?;
                    }
                }
                self.pending_fetches.keepalive_bytes = self
                    .pending_fetches
                    .keepalive_bytes
                    .saturating_sub(op.keepalive_reserved);
                let _ = self.take_pending_task(id)?;
            }
            FetchEvent::Failed(msg) => {
                self.finish_op_failure(id, op, &msg)?;
            }
        }
        Ok(())
    }

    fn resolve_async_fetch_response(
        &mut self,
        id: FetchId,
        op: PendingFetchOp,
        task: Val<'gc>,
        js_resp: Val<'gc>,
        done: bool,
    ) -> Result<(), Fail<'gc>> {
        self.set_str(task, "response", js_resp, true)?;
        let p = self.get_str(task, "promise")?;
        if let Some(p_cell) = p.cell {
            self.async_resolve_result(p_cell, js_resp)?;
        }
        if done {
            self.pending_fetches.keepalive_bytes = self
                .pending_fetches
                .keepalive_bytes
                .saturating_sub(op.keepalive_reserved);
            let _ = self.take_pending_task(id)?;
        } else {
            self.pending_fetches.ops.insert(id, op);
        }
        Ok(())
    }

    fn handle_async_xhr_event(
        &mut self,
        id: FetchId,
        mut op: PendingFetchOp,
        event: FetchEvent,
    ) -> Result<(), Fail<'gc>> {
        match event {
            FetchEvent::Head(head) => match evaluate_fetch_head(&op.hop, &op.last_req, &head) {
                HeadDecision::Redirect { next_hop } => {
                    if let Some(host) = self.fetch_host.as_mut() {
                        host.cancel(id);
                    }
                    let fail_target = match &op.owner {
                        PendingOpOwner::Xhr { key, send_gen, .. } => Some((key.clone(), *send_gen)),
                        PendingOpOwner::Fetch => None,
                    };
                    if self.start_hop_op(op.owner, next_hop, 0)?.is_err()
                        && let Some((key, send_gen)) = fail_target
                    {
                        self.xhr_on_net_failed(&key, send_gen)?;
                    }
                }
                HeadDecision::Response {
                    final_url,
                    status,
                    status_text,
                    headers,
                    ..
                } => {
                    let expected_total = headers
                        .iter()
                        .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
                        .and_then(|(_, v)| v.trim().parse::<f64>().ok())
                        .filter(|n| n.is_finite() && *n > 0.0)
                        .unwrap_or(0.0);
                    if let PendingOpOwner::Xhr {
                        ref key,
                        send_gen,
                        has_body,
                        req_len,
                        ref mut head_sent,
                        expected_total: ref mut total_out,
                        ..
                    } = op.owner
                    {
                        *total_out = expected_total;
                        *head_sent = true;
                        let key_copy = key.clone();
                        if !self.xhr_on_net_head(
                            &key_copy,
                            send_gen,
                            has_body,
                            req_len,
                            &final_url,
                            status,
                            &status_text,
                            &headers,
                        )? {
                            if let Some(host) = self.fetch_host.as_mut() {
                                host.cancel(id);
                            }
                            return Ok(());
                        }
                    }
                    self.pending_fetches.ops.insert(id, op);
                }
                HeadDecision::OpaqueRedirect { .. }
                | HeadDecision::Opaque
                | HeadDecision::Error(_) => {
                    if let Some(host) = self.fetch_host.as_mut() {
                        host.cancel(id);
                    }
                    if let PendingOpOwner::Xhr { key, send_gen, .. } = op.owner {
                        self.xhr_on_net_failed(&key, send_gen)?;
                    }
                }
            },
            FetchEvent::Data(chunk) => {
                if !chunk.is_empty()
                    && let PendingOpOwner::Xhr {
                        ref key,
                        send_gen,
                        ref mut resp_body,
                        expected_total,
                        ..
                    } = op.owner
                {
                    let chunk_len = chunk.len();
                    resp_body.extend_from_slice(&chunk);
                    let key_copy = key.clone();
                    let snapshot = resp_body.clone();
                    let keep =
                        self.xhr_on_net_data(&key_copy, send_gen, snapshot, expected_total)?;
                    if let Some(host) = self.fetch_host.as_mut() {
                        if keep {
                            host.credit(id, chunk_len);
                        } else {
                            host.cancel(id);
                            return Ok(());
                        }
                    }
                }
                self.pending_fetches.ops.insert(id, op);
            }
            FetchEvent::End => {
                if let PendingOpOwner::Xhr {
                    key,
                    send_gen,
                    resp_body,
                    expected_total,
                    ..
                } = op.owner
                {
                    self.xhr_on_net_end(&key, send_gen, resp_body, expected_total)?;
                }
            }
            FetchEvent::Failed(_) => {
                if let PendingOpOwner::Xhr { key, send_gen, .. } = op.owner {
                    self.xhr_on_net_failed(&key, send_gen)?;
                }
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_lines)]
    pub(crate) fn run_fetch_network(
        &mut self,
        params: FetchNetworkParams,
    ) -> Result<FetchNetworkOutcome, Fail<'gc>> {
        let url = params.url;
        let method = params.method;
        let mode = params.mode;
        let credentials = params.credentials;
        let redirect = params.redirect;
        let headers = params.headers;
        let body = params.body;

        // 1. `data:` scheme (WHATWG Fetch §4.2)
        if url.starts_with("data:") {
            let Some((ct, mut data_bytes)) = parse_data_url(&url) else {
                return Ok(FetchNetworkOutcome::Error(
                    "Failed to fetch invalid data: URL".to_owned(),
                ));
            };
            if method == "HEAD" {
                data_bytes.clear();
            }
            return Ok(FetchNetworkOutcome::Response {
                resp_type: "basic",
                final_url: url,
                redirected: false,
                status: 200,
                status_text: "OK".to_owned(),
                headers: vec![("content-type".to_owned(), ct)],
                body: data_bytes,
            });
        }

        // 2. `blob:` scheme (W3C File API §8 / Fetch §4.2)
        if url.starts_with("blob:") {
            if method != "GET" {
                return Ok(FetchNetworkOutcome::Error(
                    "blob: URL fetch only supports GET".to_owned(),
                ));
            }
            let Some((blob_bytes, mime)) = self.resolve_blob_url(&url)? else {
                return Ok(FetchNetworkOutcome::Error(
                    "Failed to fetch revoked or unknown blob: URL".to_owned(),
                ));
            };
            let mut resp_headers =
                vec![("content-length".to_owned(), blob_bytes.len().to_string())];
            if !mime.is_empty() {
                resp_headers.push(("content-type".to_owned(), mime));
            }
            return Ok(FetchNetworkOutcome::Response {
                resp_type: "basic",
                final_url: url,
                redirected: false,
                status: 200,
                status_text: "OK".to_owned(),
                headers: resp_headers,
                body: blob_bytes,
            });
        }

        let mut hop = self.initial_hop_state(
            FetchNetworkParams {
                url,
                method,
                headers,
                body,
                mode,
                credentials,
                redirect,
                reject_url_credentials: params.reject_url_credentials,
            },
            false,
        )?;
        loop {
            let (ready_hop, host_req) = match prepare_fetch_hop(hop) {
                HopPlan::Error(msg) => return Ok(FetchNetworkOutcome::Error(msg)),
                HopPlan::Send { hop, host_req } => (hop, host_req),
                HopPlan::Preflight {
                    hop,
                    pre_req,
                    host_req,
                    unsafe_headers,
                } => {
                    let Ok(pre_resp) = self.invoke_fetch_host(&pre_req) else {
                        return Ok(FetchNetworkOutcome::Error(
                            "CORS preflight failed".to_owned(),
                        ));
                    };
                    if !verify_cors_preflight(
                        pre_resp.status,
                        pre_resp.redirected,
                        &pre_resp.headers,
                        &hop.doc_origin_serialized,
                        hop.with_cors_credentials,
                        &hop.method,
                        &unsafe_headers,
                    ) {
                        return Ok(FetchNetworkOutcome::Error(
                            "CORS preflight rejected by server".to_owned(),
                        ));
                    }
                    (hop, host_req)
                }
            };
            match self.invoke_fetch_host(&host_req) {
                Ok(resp) => {
                    let head = HostFetchHead {
                        url: resp.url,
                        status: resp.status,
                        status_text: resp.status_text,
                        headers: resp.headers,
                        redirected: resp.redirected,
                    };
                    match evaluate_fetch_head(&ready_hop, &host_req, &head) {
                        HeadDecision::Redirect { next_hop } => hop = next_hop,
                        HeadDecision::OpaqueRedirect { url } => {
                            return Ok(FetchNetworkOutcome::OpaqueRedirect { url });
                        }
                        HeadDecision::Opaque => return Ok(FetchNetworkOutcome::Opaque),
                        HeadDecision::Response {
                            resp_type,
                            final_url,
                            redirected,
                            status,
                            status_text,
                            headers,
                            suppress_body,
                        } => {
                            return Ok(FetchNetworkOutcome::Response {
                                resp_type,
                                final_url,
                                redirected,
                                status,
                                status_text,
                                headers,
                                body: if suppress_body { Vec::new() } else { resp.body },
                            });
                        }
                        HeadDecision::Error(msg) => return Ok(FetchNetworkOutcome::Error(msg)),
                    }
                }
                Err(err_msg) => {
                    return Ok(FetchNetworkOutcome::Error(format!(
                        "Failed to fetch: {err_msg}"
                    )));
                }
            }
        }
    }

    fn invoke_fetch_host(&mut self, req: &HostFetchRequest) -> Result<HostFetchResponse, String> {
        let Some(mut fetch_host) = self.fetch_host.take() else {
            return Err("network host unavailable".to_owned());
        };
        // Suspend cooperative JS CPU deadlines across synchronous host network
        // I/O so TLS/HTTP RTT never falsely aborts post-fetch JS handlers.
        let io_start = std::time::Instant::now();
        let res = fetch_host.fetch(req);
        let io_elapsed = io_start.elapsed();
        if let Some(deadline) = self.eval_deadline.as_mut() {
            *deadline += io_elapsed;
        }
        if let Some(deadline) = self.task_deadline.as_mut() {
            *deadline += io_elapsed;
        }
        self.fetch_host = Some(fetch_host);
        res
    }
}

fn prepare_fetch_hop(mut hop: FetchHopState) -> HopPlan {
    let Ok(target_parsed) = ParsedUrl::parse(&hop.url) else {
        return HopPlan::Error("Invalid fetch URL".to_owned());
    };
    if !matches!(target_parsed.scheme(), "http" | "https") {
        return HopPlan::Error(format!(
            "Fetch scheme '{}' is not supported",
            target_parsed.scheme()
        ));
    }
    if hop.reject_url_credentials
        && (!target_parsed.username().is_empty() || !target_parsed.password().is_empty())
    {
        return HopPlan::Error("Fetch URL cannot include credentials".to_owned());
    }
    if let Some(port) = target_parsed.port()
        && is_bad_port(port)
    {
        return HopPlan::Error(format!("Fetch blocked bad port {port}"));
    }

    let is_same_origin =
        !hop.crossed_origin && hop.doc_origin.as_ref() == Some(&target_parsed.origin());
    hop.is_same_origin = is_same_origin;
    hop.crossed_origin = !is_same_origin;
    if !is_same_origin && hop.mode == "same-origin" {
        return HopPlan::Error("Fetch blocked by 'same-origin' mode".to_owned());
    }

    if (!is_same_origin || !matches!(hop.method.as_str(), "GET" | "HEAD"))
        && !hop.headers.iter().any(|(k, _)| k == "origin")
    {
        hop.headers
            .push(("origin".to_owned(), hop.doc_origin_serialized.clone()));
    }

    hop.wire_credentials = match hop.credentials.as_str() {
        "include" => "include",
        "same-origin" if is_same_origin => "same-origin",
        _ => "omit",
    };
    hop.with_cors_credentials = hop.credentials == "include";

    let host_req = HostFetchRequest {
        url: hop.url.clone(),
        method: hop.method.clone(),
        headers: hop.headers.clone(),
        body: hop.body.clone(),
        mode: hop.mode.clone(),
        credentials: hop.wire_credentials.to_owned(),
        redirect: "manual".to_owned(),
    };

    if !is_same_origin && hop.mode == "cors" {
        let mut unsafe_headers: Vec<String> = hop
            .headers
            .iter()
            .filter(|(k, v)| k != "origin" && !is_cors_safelisted_request_header(k, v))
            .map(|(k, _)| k.clone())
            .collect();
        unsafe_headers.sort();
        unsafe_headers.dedup();
        let needs_preflight =
            !matches!(hop.method.as_str(), "GET" | "HEAD" | "POST") || !unsafe_headers.is_empty();
        if needs_preflight {
            let mut pre_headers = vec![
                ("origin".to_owned(), hop.doc_origin_serialized.clone()),
                (
                    "access-control-request-method".to_owned(),
                    hop.method.clone(),
                ),
            ];
            if !unsafe_headers.is_empty() {
                pre_headers.push((
                    "access-control-request-headers".to_owned(),
                    unsafe_headers.join(","),
                ));
            }
            let pre_req = HostFetchRequest {
                url: hop.url.clone(),
                method: "OPTIONS".to_owned(),
                headers: pre_headers,
                body: Vec::new(),
                mode: "cors".to_owned(),
                credentials: "omit".to_owned(),
                redirect: "error".to_owned(),
            };
            return HopPlan::Preflight {
                hop,
                pre_req,
                host_req,
                unsafe_headers,
            };
        }
    }
    HopPlan::Send { hop, host_req }
}

fn evaluate_fetch_head(
    hop: &FetchHopState,
    host_req: &HostFetchRequest,
    head: &HostFetchHead,
) -> HeadDecision {
    let final_url = if head.url.is_empty() {
        hop.url.clone()
    } else {
        head.url.clone()
    };
    let location = head
        .headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("location"))
        .map(|(_, v)| v);
    let is_redirect = matches!(head.status, 301 | 302 | 303 | 307 | 308);
    if is_redirect
        && !hop.is_same_origin
        && hop.mode == "cors"
        && !verify_cors_response(
            &head.headers,
            &hop.doc_origin_serialized,
            hop.with_cors_credentials,
        )
    {
        return HeadDecision::Error("Redirect blocked by CORS policy".to_owned());
    }
    if hop.redirect == "manual" && is_redirect && location.is_some() {
        return HeadDecision::OpaqueRedirect {
            url: hop.url.clone(),
        };
    }
    if hop.redirect == "error" && (head.redirected || (is_redirect && location.is_some())) {
        return HeadDecision::Error("Fetch redirect blocked by redirect: 'error'".to_owned());
    }
    if is_redirect && let Some(location) = location {
        let Ok(target_parsed) = ParsedUrl::parse(&hop.url) else {
            return HeadDecision::Error("Invalid fetch URL".to_owned());
        };
        let Ok(next) = ParsedUrl::parse_with_base(location, Some(&target_parsed)) else {
            return HeadDecision::Error("Invalid redirect URL".to_owned());
        };
        if hop.redirects == 20 {
            return HeadDecision::Error("Too many redirects".to_owned());
        }
        let mut next_hop = hop.clone();
        next_hop.redirects += 1;
        next_hop.headers.clone_from(&host_req.headers);
        next_hop.body.clone_from(&host_req.body);
        next_hop.headers.retain(|(k, _)| k != "origin");
        if next.origin() != target_parsed.origin() {
            next_hop.headers.retain(|(k, _)| k != "authorization");
            if !hop.is_same_origin {
                "null".clone_into(&mut next_hop.doc_origin_serialized);
            }
        }
        if (matches!(head.status, 301 | 302) && next_hop.method == "POST")
            || (head.status == 303 && !matches!(next_hop.method.as_str(), "GET" | "HEAD"))
        {
            "GET".clone_into(&mut next_hop.method);
            next_hop.body.clear();
            next_hop.headers.retain(|(k, _)| {
                !matches!(
                    k.as_str(),
                    "content-encoding" | "content-language" | "content-location" | "content-type"
                )
            });
        }
        next_hop.url = next.serialize(true);
        return HeadDecision::Redirect { next_hop };
    }

    let final_same_origin =
        ParsedUrl::parse(&final_url).is_ok_and(|u| hop.doc_origin.as_ref() == Some(&u.origin()));
    let effective_cross_origin = !hop.is_same_origin || !final_same_origin;
    if effective_cross_origin {
        if hop.mode == "same-origin" {
            return HeadDecision::Error("Cross-origin fetch redirect blocked".to_owned());
        }
        if hop.mode == "no-cors" {
            return HeadDecision::Opaque;
        }
        if !verify_cors_response(
            &head.headers,
            &hop.doc_origin_serialized,
            hop.with_cors_credentials,
        ) {
            return HeadDecision::Error("Cross-origin response blocked by CORS policy".to_owned());
        }
    }
    let resp_type = if effective_cross_origin {
        "cors"
    } else {
        "basic"
    };
    let filtered_headers = filter_response_headers(
        &head.headers,
        effective_cross_origin,
        hop.with_cors_credentials,
    );
    let suppress_body = hop.method == "HEAD" || matches!(head.status, 101 | 204 | 205 | 304);
    HeadDecision::Response {
        resp_type,
        final_url,
        redirected: hop.redirects > 0 || head.redirected,
        status: head.status,
        status_text: head.status_text.clone(),
        headers: filtered_headers,
        suppress_body,
    }
}

fn verify_cors_response(
    headers: &[(String, String)],
    origin: &str,
    with_credentials: bool,
) -> bool {
    let acao: Vec<&str> = headers
        .iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case("access-control-allow-origin"))
        .map(|(_, v)| v.trim())
        .collect();
    if acao.len() != 1 {
        return false;
    }
    let allowed = acao[0];
    if allowed.is_empty() || allowed.contains(',') {
        return false;
    }
    if allowed == "*" && !with_credentials {
        return true;
    }
    if allowed != origin {
        return false;
    }
    if with_credentials {
        let acac: Vec<&str> = headers
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case("access-control-allow-credentials"))
            .map(|(_, v)| v.trim())
            .collect();
        return acac.len() == 1 && acac[0] == "true";
    }
    true
}

fn verify_cors_preflight(
    status: u16,
    redirected: bool,
    headers: &[(String, String)],
    origin: &str,
    with_credentials: bool,
    method: &str,
    unsafe_headers: &[String],
) -> bool {
    if !(200..=299).contains(&status) || redirected {
        return false;
    }
    if !verify_cors_response(headers, origin, with_credentials) {
        return false;
    }
    let allowed_methods: Vec<String> = headers
        .iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case("access-control-allow-methods"))
        .flat_map(|(_, v)| v.split(','))
        .map(|m| m.trim().to_owned())
        .filter(|m| !m.is_empty())
        .collect();
    let method_ok = matches!(method, "GET" | "HEAD" | "POST")
        || (!with_credentials && allowed_methods.iter().any(|m| m == "*"))
        || allowed_methods.iter().any(|m| {
            if matches!(
                method,
                "DELETE" | "GET" | "HEAD" | "OPTIONS" | "POST" | "PUT"
            ) {
                m.eq_ignore_ascii_case(method)
            } else {
                m == method
            }
        });
    if !method_ok {
        return false;
    }
    if !unsafe_headers.is_empty() {
        let allowed_headers: Vec<String> = headers
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case("access-control-allow-headers"))
            .flat_map(|(_, v)| v.split(','))
            .map(|h| h.trim().to_ascii_lowercase())
            .filter(|h| !h.is_empty())
            .collect();
        let wildcard = !with_credentials && allowed_headers.iter().any(|h| h == "*");
        for needed in unsafe_headers {
            if needed == "authorization" {
                if !allowed_headers.iter().any(|h| h == "authorization") {
                    return false;
                }
            } else if !wildcard && !allowed_headers.iter().any(|h| h == needed) {
                return false;
            }
        }
    }
    true
}

fn filter_response_headers(
    headers: &[(String, String)],
    is_cors_filtered: bool,
    with_credentials: bool,
) -> HeaderList {
    let mut exposed: Vec<String> = Vec::new();
    let mut expose_all = false;
    if is_cors_filtered {
        for (k, v) in headers {
            if k.eq_ignore_ascii_case("access-control-expose-headers") {
                for token in v.split(',').map(str::trim).filter(|t| !t.is_empty()) {
                    if token == "*" && !with_credentials {
                        expose_all = true;
                    } else {
                        exposed.push(token.to_ascii_lowercase());
                    }
                }
            }
        }
    }
    headers
        .iter()
        .filter(|(k, _)| {
            let lower = k.to_ascii_lowercase();
            if matches!(lower.as_str(), "set-cookie" | "set-cookie2") {
                return false;
            }
            if !is_cors_filtered || expose_all {
                return true;
            }
            matches!(
                lower.as_str(),
                "cache-control"
                    | "content-language"
                    | "content-length"
                    | "content-type"
                    | "expires"
                    | "last-modified"
                    | "pragma"
            ) || exposed.contains(&lower)
        })
        .map(|(k, v)| (k.to_ascii_lowercase(), v.clone()))
        .collect()
}
