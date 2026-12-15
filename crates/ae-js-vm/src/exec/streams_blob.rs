//! W3C File API (`Blob`, `File`, `URL.createObjectURL` / `revokeObjectURL`),
//! WHATWG Streams (`ReadableStream`, `ReadableStreamDefaultReader`,
//! `ReadableStreamDefaultController`), and `window.navigator`.
//!
//! Spec: W3C File API §§4–5 & §8 (`blob:` URL store), WHATWG Streams §4
//! (`ReadableStream`), and WHATWG HTML §8.8 (`Navigator`).

use ae_gc::{Gc, GcError, GcScope};
use ae_url::Url as ParsedUrl;

use super::exec_run::fail_gc;
use super::{CallMode, Fail, Interp, PKey, Val, host};
use crate::buffer::EL_UINT8;
use crate::cell::{
    JsCell, KIND_ARRAY_BUFFER, KIND_DATA_VIEW, KIND_FUNCTION, KIND_ORDINARY,
    KIND_SHARED_ARRAY_BUFFER, KIND_STRING, KIND_TYPED_ARRAY, Key, Prop,
};
use crate::native::{
    DOM_CACHE_ROOT, SYM_ASYNC_ITERATOR, SYM_TO_STRING_TAG, URL_BASE_ROOT, apply_new_target,
    def_accessor_pair, def_gc, def_gc_key, make_fn,
};
use crate::value;

// Native IDs reserved in the 3963..=4035 range (between N_FILE_READER_CTOR = 3962
// and temporal::N_TEMPORAL_BASE = 4096).
pub(crate) const N_BLOB_CTOR: u32 = 3963;
pub(crate) const N_BLOB_SIZE: u32 = 3964;
pub(crate) const N_BLOB_TYPE: u32 = 3965;
pub(crate) const N_BLOB_SLICE: u32 = 3966;
pub(crate) const N_BLOB_TEXT: u32 = 3967;
pub(crate) const N_BLOB_ARRAY_BUFFER: u32 = 3968;
pub(crate) const N_BLOB_BYTES: u32 = 3969;
pub(crate) const N_BLOB_STREAM: u32 = 3970;

pub(crate) const N_FILE_CTOR: u32 = 3971;
pub(crate) const N_FILE_NAME: u32 = 3972;
pub(crate) const N_FILE_LAST_MODIFIED: u32 = 3973;
pub(crate) const N_FILE_WEBKIT_REL_PATH: u32 = 3974;

pub(crate) const N_URL_CREATE_OBJECT_URL: u32 = 3975;
pub(crate) const N_URL_REVOKE_OBJECT_URL: u32 = 3976;

pub(crate) const N_RS_CTOR: u32 = 3978;
pub(crate) const N_RS_FROM_STATIC: u32 = 3979;
pub(crate) const N_RS_LOCKED: u32 = 3980;
pub(crate) const N_RS_CANCEL: u32 = 3981;
pub(crate) const N_RS_GET_READER: u32 = 3982;
pub(crate) const N_RS_TEE: u32 = 3983;
pub(crate) const N_RS_VALUES: u32 = 3984;

pub(crate) const N_RS_READER_CTOR: u32 = 3986;
pub(crate) const N_RS_READER_CLOSED: u32 = 3987;
pub(crate) const N_RS_READER_CANCEL: u32 = 3988;
pub(crate) const N_RS_READER_READ: u32 = 3989;
pub(crate) const N_RS_READER_RELEASE_LOCK: u32 = 3990;

pub(crate) const N_RS_CTRL_CTOR: u32 = 3992;
pub(crate) const N_RS_CTRL_DESIRED_SIZE: u32 = 3993;
pub(crate) const N_RS_CTRL_CLOSE: u32 = 3994;
pub(crate) const N_RS_CTRL_ENQUEUE: u32 = 3995;
pub(crate) const N_RS_CTRL_ERROR: u32 = 3996;

pub(crate) const N_RS_ITER_NEXT: u32 = 3998;
pub(crate) const N_RS_ITER_RETURN: u32 = 3999;

// Internal Promise reaction callbacks for ReadableStream & consumption.
pub(crate) const N_RS_START_FULFILLED: u32 = 4001;
pub(crate) const N_RS_START_REJECTED: u32 = 4002;
pub(crate) const N_RS_PULL_FULFILLED: u32 = 4003;
pub(crate) const N_RS_PULL_REJECTED: u32 = 4004;
pub(crate) const N_RS_CANCEL_FULFILLED: u32 = 4005;
pub(crate) const N_RS_CANCEL_REJECTED: u32 = 4006;
pub(crate) const N_RS_TEE_PULL: u32 = 4007;
pub(crate) const N_RS_TEE_READ_FULFILLED: u32 = 4008;
pub(crate) const N_RS_TEE_READ_REJECTED: u32 = 4009;
pub(crate) const N_RS_TEE_CANCEL_1: u32 = 4010;
pub(crate) const N_RS_TEE_CANCEL_2: u32 = 4011;
pub(crate) const N_RS_ITER_STEP_FULFILLED: u32 = 4012;
pub(crate) const N_RS_ITER_STEP_REJECTED: u32 = 4013;
pub(crate) const N_RS_ITER_RETURN_DONE: u32 = 4014;
pub(crate) const N_RS_CONSUME_STEP_FULFILLED: u32 = 4015;
pub(crate) const N_RS_CONSUME_STEP_REJECTED: u32 = 4016;
pub(crate) const N_RS_FROM_PULL: u32 = 4017;
pub(crate) const N_RS_FROM_NEXT_FULFILLED: u32 = 4018;
pub(crate) const N_RS_FROM_NEXT_REJECTED: u32 = 4019;
pub(crate) const N_RS_PIPE_WRITE_REJECTED: u32 = 4020;

pub(crate) const N_NAVIGATOR_SEND_BEACON: u32 = 4022;
pub(crate) const N_NAVIGATOR_CLIPBOARD_WRITE_TEXT: u32 = 4023;
pub(crate) const N_NAVIGATOR_CLIPBOARD_READ_TEXT: u32 = 4024;
pub(crate) const N_NAVIGATOR_ONLINE: u32 = 4025;
pub(crate) const N_NAVIGATOR_COOKIE_ENABLED: u32 = 4026;
pub(crate) const N_NAVIGATOR_WEBDRIVER: u32 = 4027;
pub(crate) const N_NAVIGATOR_HW_CONCURRENCY: u32 = 4028;
pub(crate) const N_NAVIGATOR_MAX_TOUCH_POINTS: u32 = 4029;
pub(crate) const N_RS_PIPE_TO: u32 = 4030;
pub(crate) const N_RS_PIPE_THROUGH: u32 = 4031;
pub(crate) const N_RS_PIPE_STEP_FULFILLED: u32 = 4032;
pub(crate) const N_RS_PIPE_STEP_REJECTED: u32 = 4033;
pub(crate) const N_RS_PIPE_WRITE_FULFILLED: u32 = 4034;
pub(crate) const N_STREAMS_BLOB_LAST: u32 = 4035;

pub(crate) const BRAND_BLOB: u32 = 0x424C_4F42;
pub(crate) const BRAND_FILE: u32 = 0x4649_4C45;
pub(crate) const BRAND_READABLE_STREAM: u32 = 0x5253_5452;
const BRAND_RS_DEFAULT_READER: u32 = 0x5253_5244;
const BRAND_RS_DEFAULT_CTRL: u32 = 0x5253_4354;
const BRAND_RS_ASYNC_ITER: u32 = 0x5253_4149;

const KEY_BLOB_PROTO: &str = "\0blobProto";
const KEY_FILE_PROTO: &str = "\0fileProto";
const KEY_RS_PROTO: &str = "\0rsProto";
const KEY_RS_READER_PROTO: &str = "\0rsReaderProto";
const KEY_RS_CTRL_PROTO: &str = "\0rsCtrlProto";
const KEY_RS_ASYNC_ITER_PROTO: &str = "\0rsAsyncIterProto";
const KEY_BLOB_URL_STORE: &str = "\0blobUrlStore";
const KEY_BLOB_URL_SEQ: &str = "\0blobUrlSeq";

pub(crate) fn owns(id: u32) -> bool {
    (N_BLOB_CTOR..=N_STREAMS_BLOB_LAST).contains(&id) || super::streams_writable::owns(id)
}

pub(super) fn proto_with_tag<'gc>(
    scope: &mut GcScope<'gc>,
    parent_proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    tag_name: &str,
) -> Result<Gc<'gc, JsCell>, GcError> {
    let proto = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_ORDINARY);
        cell.proto = token.field(parent_proto);
        cell
    })?;
    let tag = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_STRING);
        cell.extensible = false;
        tag_name.clone_into(&mut cell.text);
        cell.proto = token.field(string_proto);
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

fn alloc_str_cell<'gc>(
    scope: &mut GcScope<'gc>,
    string_proto: Gc<'gc, JsCell>,
    text: &str,
) -> Result<Gc<'gc, JsCell>, GcError> {
    scope.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_STRING);
        cell.extensible = false;
        text.clone_into(&mut cell.text);
        cell.proto = token.field(string_proto);
        cell
    })
}

/// Installs `Blob`, `File`, `URL.createObjectURL`/`revokeObjectURL`,
/// `ReadableStream*`, and `window.navigator`.
#[allow(clippy::too_many_lines)]
pub(crate) fn install<'gc>(
    scope: &mut GcScope<'gc>,
    global: Gc<'gc, JsCell>,
    cache: Gc<'gc, JsCell>,
    object_proto: Gc<'gc, JsCell>,
    array_proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
) -> Result<(), GcError> {
    // 1. Blob
    let blob_proto = proto_with_tag(scope, object_proto, string_proto, "Blob")?;
    for (name, id) in [("size", N_BLOB_SIZE), ("type", N_BLOB_TYPE)] {
        let getter = make_fn(scope, &format!("get {name}"), 0, id, function_proto, false)?;
        def_accessor_pair(scope, blob_proto, name, Some(getter), None)?;
    }
    for (name, len, id) in [
        ("slice", 0, N_BLOB_SLICE),
        ("text", 0, N_BLOB_TEXT),
        ("arrayBuffer", 0, N_BLOB_ARRAY_BUFFER),
        ("bytes", 0, N_BLOB_BYTES),
        ("stream", 0, N_BLOB_STREAM),
    ] {
        let f = make_fn(scope, name, len, id, function_proto, false)?;
        def_gc(scope, blob_proto, name, f, true, true, true)?;
    }
    let blob_ctor = make_fn(scope, "Blob", 0, N_BLOB_CTOR, function_proto, true)?;
    def_gc(
        scope,
        blob_ctor,
        "prototype",
        blob_proto,
        false,
        false,
        false,
    )?;
    def_gc(
        scope,
        blob_proto,
        "constructor",
        blob_ctor,
        true,
        false,
        true,
    )?;
    def_gc(scope, global, "Blob", blob_ctor, true, false, true)?;
    def_gc(
        scope,
        cache,
        KEY_BLOB_PROTO,
        blob_proto,
        false,
        false,
        false,
    )?;

    // 2. File (inherits Blob)
    let file_proto = proto_with_tag(scope, blob_proto, string_proto, "File")?;
    for (name, id) in [
        ("name", N_FILE_NAME),
        ("lastModified", N_FILE_LAST_MODIFIED),
        ("webkitRelativePath", N_FILE_WEBKIT_REL_PATH),
    ] {
        let getter = make_fn(scope, &format!("get {name}"), 0, id, function_proto, false)?;
        def_accessor_pair(scope, file_proto, name, Some(getter), None)?;
    }
    let file_ctor = make_fn(scope, "File", 2, N_FILE_CTOR, blob_ctor, true)?;
    def_gc(
        scope,
        file_ctor,
        "prototype",
        file_proto,
        false,
        false,
        false,
    )?;
    def_gc(
        scope,
        file_proto,
        "constructor",
        file_ctor,
        true,
        false,
        true,
    )?;
    def_gc(scope, global, "File", file_ctor, true, false, true)?;
    def_gc(
        scope,
        cache,
        KEY_FILE_PROTO,
        file_proto,
        false,
        false,
        false,
    )?;

    // 3. Hidden blob URL store (URL.createObjectURL / revokeObjectURL are attached in native.rs)
    let store = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_ORDINARY);
        cell.proto = token.field(object_proto);
        cell
    })?;
    def_gc(scope, cache, KEY_BLOB_URL_STORE, store, true, false, true)?;

    // 4. ReadableStream
    let rs_proto = proto_with_tag(scope, object_proto, string_proto, "ReadableStream")?;
    let locked_get = make_fn(scope, "get locked", 0, N_RS_LOCKED, function_proto, false)?;
    def_accessor_pair(scope, rs_proto, "locked", Some(locked_get), None)?;
    for (name, len, id) in [
        ("cancel", 0, N_RS_CANCEL),
        ("getReader", 0, N_RS_GET_READER),
        ("pipeThrough", 1, N_RS_PIPE_THROUGH),
        ("pipeTo", 1, N_RS_PIPE_TO),
        ("tee", 0, N_RS_TEE),
    ] {
        let f = make_fn(scope, name, len, id, function_proto, false)?;
        def_gc(scope, rs_proto, name, f, true, true, true)?;
    }
    let values_fn = make_fn(scope, "values", 0, N_RS_VALUES, function_proto, false)?;
    def_gc(scope, rs_proto, "values", values_fn, true, true, true)?;
    def_gc_key(
        scope,
        rs_proto,
        Key::Sym(SYM_ASYNC_ITERATOR),
        values_fn,
        true,
        false,
        true,
    )?;
    let rs_ctor = make_fn(scope, "ReadableStream", 0, N_RS_CTOR, function_proto, true)?;
    let rs_from = make_fn(scope, "from", 1, N_RS_FROM_STATIC, function_proto, false)?;
    def_gc(scope, rs_ctor, "from", rs_from, true, true, true)?;
    def_gc(scope, rs_ctor, "prototype", rs_proto, false, false, false)?;
    def_gc(scope, rs_proto, "constructor", rs_ctor, true, false, true)?;
    def_gc(scope, global, "ReadableStream", rs_ctor, true, false, true)?;
    def_gc(scope, cache, KEY_RS_PROTO, rs_proto, false, false, false)?;

    // 5. ReadableStreamDefaultReader
    let reader_proto = proto_with_tag(
        scope,
        object_proto,
        string_proto,
        "ReadableStreamDefaultReader",
    )?;
    let closed_get = make_fn(
        scope,
        "get closed",
        0,
        N_RS_READER_CLOSED,
        function_proto,
        false,
    )?;
    def_accessor_pair(scope, reader_proto, "closed", Some(closed_get), None)?;
    for (name, len, id) in [
        ("cancel", 0, N_RS_READER_CANCEL),
        ("read", 0, N_RS_READER_READ),
        ("releaseLock", 0, N_RS_READER_RELEASE_LOCK),
    ] {
        let f = make_fn(scope, name, len, id, function_proto, false)?;
        def_gc(scope, reader_proto, name, f, true, true, true)?;
    }
    let reader_ctor = make_fn(
        scope,
        "ReadableStreamDefaultReader",
        1,
        N_RS_READER_CTOR,
        function_proto,
        true,
    )?;
    def_gc(
        scope,
        reader_ctor,
        "prototype",
        reader_proto,
        false,
        false,
        false,
    )?;
    def_gc(
        scope,
        reader_proto,
        "constructor",
        reader_ctor,
        true,
        false,
        true,
    )?;
    def_gc(
        scope,
        global,
        "ReadableStreamDefaultReader",
        reader_ctor,
        true,
        false,
        true,
    )?;
    def_gc(
        scope,
        cache,
        KEY_RS_READER_PROTO,
        reader_proto,
        false,
        false,
        false,
    )?;

    // 6. ReadableStreamDefaultController
    let ctrl_proto = proto_with_tag(
        scope,
        object_proto,
        string_proto,
        "ReadableStreamDefaultController",
    )?;
    let ds_get = make_fn(
        scope,
        "get desiredSize",
        0,
        N_RS_CTRL_DESIRED_SIZE,
        function_proto,
        false,
    )?;
    def_accessor_pair(scope, ctrl_proto, "desiredSize", Some(ds_get), None)?;
    for (name, len, id) in [
        ("close", 0, N_RS_CTRL_CLOSE),
        ("enqueue", 0, N_RS_CTRL_ENQUEUE),
        ("error", 0, N_RS_CTRL_ERROR),
    ] {
        let f = make_fn(scope, name, len, id, function_proto, false)?;
        def_gc(scope, ctrl_proto, name, f, true, true, true)?;
    }
    let ctrl_ctor = make_fn(
        scope,
        "ReadableStreamDefaultController",
        0,
        N_RS_CTRL_CTOR,
        function_proto,
        true,
    )?;
    def_gc(
        scope,
        ctrl_ctor,
        "prototype",
        ctrl_proto,
        false,
        false,
        false,
    )?;
    def_gc(
        scope,
        ctrl_proto,
        "constructor",
        ctrl_ctor,
        true,
        false,
        true,
    )?;
    def_gc(
        scope,
        global,
        "ReadableStreamDefaultController",
        ctrl_ctor,
        true,
        false,
        true,
    )?;
    def_gc(
        scope,
        cache,
        KEY_RS_CTRL_PROTO,
        ctrl_proto,
        false,
        false,
        false,
    )?;

    // 7. ReadableStreamAsyncIteratorPrototype
    let async_iter_proto = proto_with_tag(
        scope,
        object_proto,
        string_proto,
        "ReadableStreamAsyncIterator",
    )?;
    let next_fn = make_fn(scope, "next", 0, N_RS_ITER_NEXT, function_proto, false)?;
    let return_fn = make_fn(scope, "return", 0, N_RS_ITER_RETURN, function_proto, false)?;
    let self_iter_fn = make_fn(
        scope,
        "[Symbol.asyncIterator]",
        0,
        N_STREAMS_BLOB_LAST,
        function_proto,
        false,
    )?;
    def_gc(scope, async_iter_proto, "next", next_fn, true, true, true)?;
    def_gc(
        scope,
        async_iter_proto,
        "return",
        return_fn,
        true,
        true,
        true,
    )?;
    def_gc_key(
        scope,
        async_iter_proto,
        Key::Sym(SYM_ASYNC_ITERATOR),
        self_iter_fn,
        true,
        false,
        true,
    )?;
    def_gc(
        scope,
        cache,
        KEY_RS_ASYNC_ITER_PROTO,
        async_iter_proto,
        false,
        false,
        false,
    )?;

    // 8. Navigator & window.navigator
    let nav_proto = proto_with_tag(scope, object_proto, string_proto, "Navigator")?;
    for (name, id) in [
        ("onLine", N_NAVIGATOR_ONLINE),
        ("cookieEnabled", N_NAVIGATOR_COOKIE_ENABLED),
        ("webdriver", N_NAVIGATOR_WEBDRIVER),
        ("hardwareConcurrency", N_NAVIGATOR_HW_CONCURRENCY),
        ("maxTouchPoints", N_NAVIGATOR_MAX_TOUCH_POINTS),
    ] {
        let getter = make_fn(scope, &format!("get {name}"), 0, id, function_proto, false)?;
        def_accessor_pair(scope, nav_proto, name, Some(getter), None)?;
    }
    let beacon_fn = make_fn(
        scope,
        "sendBeacon",
        1,
        N_NAVIGATOR_SEND_BEACON,
        function_proto,
        false,
    )?;
    def_gc(scope, nav_proto, "sendBeacon", beacon_fn, true, true, true)?;
    let nav_ctor = make_fn(scope, "Navigator", 0, N_RS_CTRL_CTOR, function_proto, true)?;
    def_gc(scope, nav_ctor, "prototype", nav_proto, false, false, false)?;
    def_gc(scope, nav_proto, "constructor", nav_ctor, true, false, true)?;
    def_gc(scope, global, "Navigator", nav_ctor, true, false, true)?;

    let nav_obj = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_ORDINARY);
        cell.proto = token.field(nav_proto);
        cell
    })?;
    let ua_str = alloc_str_cell(
        scope,
        string_proto,
        "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) AuxEngine/0.1 Chrome/131.0.0.0 Safari/537.36",
    )?;
    let app_version_str = alloc_str_cell(
        scope,
        string_proto,
        "5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) AuxEngine/0.1 Chrome/131.0.0.0 Safari/537.36",
    )?;
    let app_code_name_str = alloc_str_cell(scope, string_proto, "Mozilla")?;
    let app_name_str = alloc_str_cell(scope, string_proto, "Netscape")?;
    let product_sub_str = alloc_str_cell(scope, string_proto, "20030107")?;
    let lang_us = alloc_str_cell(scope, string_proto, "en-US")?;
    let lang_en = alloc_str_cell(scope, string_proto, "en")?;
    let platform_str = alloc_str_cell(scope, string_proto, "MacIntel")?;
    let empty_str = alloc_str_cell(scope, string_proto, "")?;
    let gecko_str = alloc_str_cell(scope, string_proto, "Gecko")?;
    let langs_arr = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(crate::cell::KIND_ARRAY);
        cell.proto = token.field(array_proto);
        cell.length = 2.0;
        cell
    })?;
    def_gc(scope, langs_arr, "0", lang_us, false, true, false)?;
    def_gc(scope, langs_arr, "1", lang_en, false, true, false)?;
    // Spec: WHATWG HTML §8.8.1.1 (NavigatorID), §8.8.1.2 (NavigatorLanguage),
    // §8.8.1.3 (NavigatorOnLine), §8.8.1.6 (NavigatorCookies), §8.8.1.7
    // (NavigatorConcurrentHardware).
    for (k, v) in [
        ("userAgent", ua_str),
        ("appVersion", app_version_str),
        ("appCodeName", app_code_name_str),
        ("appName", app_name_str),
        ("productSub", product_sub_str),
        ("language", lang_us),
        ("languages", langs_arr),
        ("platform", platform_str),
        ("vendor", empty_str),
        ("product", gecko_str),
    ] {
        def_gc(scope, nav_obj, k, v, false, true, true)?;
    }
    scope.mutate_cell(nav_obj, |cell, _| {
        for (k, v) in [
            ("cookieEnabled", value::bool_bits(true)),
            ("onLine", value::bool_bits(true)),
            ("webdriver", value::bool_bits(false)),
            ("hardwareConcurrency", value::float_bits(4.0)),
            ("maxTouchPoints", value::float_bits(0.0)),
        ] {
            let mut prop = Prop::data(Key::Str(k.to_owned()), v);
            prop.writable = false;
            cell.push_prop(prop);
        }
    })?;
    let clipboard_obj = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_ORDINARY);
        cell.proto = token.field(object_proto);
        cell
    })?;
    let write_text = make_fn(
        scope,
        "writeText",
        1,
        N_NAVIGATOR_CLIPBOARD_WRITE_TEXT,
        function_proto,
        false,
    )?;
    let read_text = make_fn(
        scope,
        "readText",
        0,
        N_NAVIGATOR_CLIPBOARD_READ_TEXT,
        function_proto,
        false,
    )?;
    def_gc(
        scope,
        clipboard_obj,
        "writeText",
        write_text,
        true,
        true,
        true,
    )?;
    def_gc(
        scope,
        clipboard_obj,
        "readText",
        read_text,
        true,
        true,
        true,
    )?;
    def_gc(
        scope,
        nav_obj,
        "clipboard",
        clipboard_obj,
        false,
        true,
        true,
    )?;

    def_gc(scope, global, "navigator", nav_obj, false, true, true)?;
    super::streams_writable::install(
        scope,
        global,
        cache,
        object_proto,
        string_proto,
        function_proto,
    )?;
    Ok(())
}

/// Dispatches `streams_blob` natives.
pub(crate) fn call<'gc>(
    vm: &mut Interp<'gc>,
    id: u32,
    callee: Val<'gc>,
    this: Val<'gc>,
    args: &[Val<'gc>],
    new_target: Val<'gc>,
    construct: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    if super::streams_writable::owns(id) {
        return super::streams_writable::call(vm, id, callee, this, args, new_target, construct);
    }
    let arg = |idx: usize| args.get(idx).copied().unwrap_or_else(Val::undef);
    match id {
        N_BLOB_CTOR => vm.blob_construct(arg(0), arg(1), args.len(), new_target, construct),
        N_BLOB_SIZE => vm.blob_size_getter(this),
        N_BLOB_TYPE => vm.blob_type_getter(this),
        N_BLOB_SLICE => vm.blob_slice(this, arg(0), arg(1), arg(2), args.len()),
        N_BLOB_TEXT => vm.blob_consume(this, BlobConsume::Text),
        N_BLOB_ARRAY_BUFFER => vm.blob_consume(this, BlobConsume::ArrayBuffer),
        N_BLOB_BYTES => vm.blob_consume(this, BlobConsume::Bytes),
        N_BLOB_STREAM => vm.blob_stream(this),

        N_FILE_CTOR => vm.file_construct(arg(0), arg(1), arg(2), args.len(), new_target, construct),
        N_FILE_NAME => vm.file_prop(this, "\0name"),
        N_FILE_LAST_MODIFIED => vm.file_prop(this, "\0lastModified"),
        N_FILE_WEBKIT_REL_PATH => {
            let _ = vm.file_cell(this)?;
            vm.new_string("")
        }

        N_URL_CREATE_OBJECT_URL => vm.url_create_object_url(arg(0), args.len()),
        N_URL_REVOKE_OBJECT_URL => vm.url_revoke_object_url(arg(0), args.len()),

        N_RS_CTOR => vm.rs_construct(arg(0), arg(1), args.len(), new_target, construct),
        N_RS_FROM_STATIC => vm.rs_from_static(arg(0), args.len()),
        N_RS_LOCKED => vm.rs_locked_getter(this),
        N_RS_CANCEL => vm.rs_cancel_method(this, arg(0)),
        N_RS_GET_READER => vm.rs_get_reader(this, arg(0), args.len()),
        N_RS_PIPE_THROUGH => vm.rs_pipe_through(this, arg(0), arg(1)),
        N_RS_PIPE_TO => vm.rs_pipe_to(this, arg(0), arg(1)),
        N_RS_TEE => vm.rs_tee(this),
        N_RS_VALUES => vm.rs_values(this, arg(0), args.len()),

        N_RS_READER_CTOR => vm.rs_reader_construct(arg(0), args.len(), new_target, construct),
        N_RS_READER_CLOSED => vm.rs_reader_closed_getter(this),
        N_RS_READER_CANCEL => vm.rs_reader_cancel(this, arg(0)),
        N_RS_READER_READ => vm.rs_reader_read(this),
        N_RS_READER_RELEASE_LOCK => vm.rs_reader_release_lock(this),

        N_RS_CTRL_CTOR => Err(vm.type_error("Illegal constructor")),
        N_RS_CTRL_DESIRED_SIZE => vm.rs_ctrl_desired_size(this),
        N_RS_CTRL_CLOSE => vm.rs_ctrl_close(this),
        N_RS_CTRL_ENQUEUE => vm.rs_ctrl_enqueue(this, arg(0)),
        N_RS_CTRL_ERROR => vm.rs_ctrl_error(this, arg(0)),

        N_RS_ITER_NEXT => vm.rs_iter_next(this),
        N_RS_ITER_RETURN => vm.rs_iter_return(this, arg(0)),
        N_STREAMS_BLOB_LAST => Ok(this),

        N_RS_START_FULFILLED => vm.rs_on_start_fulfilled(callee),
        N_RS_START_REJECTED => vm.rs_on_start_rejected(callee, arg(0)),
        N_RS_PULL_FULFILLED => vm.rs_on_pull_fulfilled(callee),
        N_RS_PULL_REJECTED => vm.rs_on_pull_rejected(callee, arg(0)),
        N_RS_CANCEL_FULFILLED => vm.rs_on_cancel_fulfilled(callee),
        N_RS_CANCEL_REJECTED => vm.rs_on_cancel_rejected(callee, arg(0)),
        N_RS_TEE_PULL => vm.rs_on_tee_pull(callee),
        N_RS_TEE_READ_FULFILLED => vm.rs_on_tee_read_fulfilled(callee, arg(0)),
        N_RS_TEE_READ_REJECTED => vm.rs_on_tee_read_rejected(callee, arg(0)),
        N_RS_TEE_CANCEL_1 => vm.rs_on_tee_cancel(callee, arg(0), true),
        N_RS_TEE_CANCEL_2 => vm.rs_on_tee_cancel(callee, arg(0), false),
        N_RS_ITER_STEP_FULFILLED => vm.rs_on_iter_step_fulfilled(callee, arg(0)),
        N_RS_ITER_STEP_REJECTED => vm.rs_on_iter_step_rejected(callee, arg(0)),
        N_RS_ITER_RETURN_DONE => vm.rs_on_iter_return_done(callee),
        N_RS_CONSUME_STEP_FULFILLED => vm.rs_on_consume_step_fulfilled(callee, arg(0)),
        N_RS_CONSUME_STEP_REJECTED => vm.rs_on_consume_step_rejected(callee, arg(0)),
        N_RS_FROM_PULL => vm.rs_on_from_pull(callee),
        N_RS_FROM_NEXT_FULFILLED => vm.rs_on_from_next_fulfilled(callee, arg(0)),
        N_RS_FROM_NEXT_REJECTED => vm.rs_on_from_next_rejected(callee, arg(0)),
        N_RS_PIPE_STEP_FULFILLED => vm.rs_on_pipe_step_fulfilled(callee, arg(0)),
        N_RS_PIPE_STEP_REJECTED => vm.rs_on_pipe_step_rejected(callee, arg(0)),
        N_RS_PIPE_WRITE_FULFILLED => vm.rs_on_pipe_write_fulfilled(callee),
        N_RS_PIPE_WRITE_REJECTED => vm.rs_on_pipe_write_rejected(callee, arg(0)),

        N_NAVIGATOR_SEND_BEACON => vm.navigator_send_beacon(arg(0), arg(1), args.len()),
        N_NAVIGATOR_CLIPBOARD_WRITE_TEXT => vm.navigator_clipboard_write(arg(0)),
        N_NAVIGATOR_CLIPBOARD_READ_TEXT => vm.navigator_clipboard_read(),
        N_NAVIGATOR_ONLINE | N_NAVIGATOR_COOKIE_ENABLED => Ok(Val::bool(true)),
        N_NAVIGATOR_WEBDRIVER => Ok(Val::bool(false)),
        N_NAVIGATOR_HW_CONCURRENCY => Ok(Val::number(4.0)),
        N_NAVIGATOR_MAX_TOUCH_POINTS => Ok(Val::number(0.0)),
        _ => Err(host(format!("unknown streams_blob native {id}"))),
    }
}

#[derive(Clone, Copy)]
enum BlobConsume {
    Text,
    ArrayBuffer,
    Bytes,
}

/// W3C File API §4.1 `type` normalization: if any code point is outside
/// `U+0020..=U+007E`, return empty string; otherwise ASCII-lowercase.
pub(crate) fn normalize_blob_mime(raw: &str) -> String {
    if raw.chars().any(|c| !('\u{0020}'..='\u{007E}').contains(&c)) {
        String::new()
    } else {
        raw.to_ascii_lowercase()
    }
}

fn convert_native_endings(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\r' {
            if chars.peek() == Some(&'\n') {
                let _ = chars.next();
            }
            out.push('\n');
        } else {
            out.push(c);
        }
    }
    out
}

impl<'gc> Interp<'gc> {
    fn sb_cache(&mut self) -> Result<Val<'gc>, Fail<'gc>> {
        let root = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_CACHE_ROOT)
            .map_err(fail_gc)?;
        Ok(Val::from_cell(root))
    }

    pub(super) fn sb_proto(&mut self, key: &str) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let cache = self.sb_cache()?;
        let v = self.get_str(cache, key)?;
        v.cell
            .ok_or_else(|| host(format!("missing streams_blob prototype {key}")))
    }

    pub(super) fn sb_callback_fn(
        &mut self,
        native_id: u32,
        target: Gc<'gc, JsCell>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let fn_proto = self.function_proto;
        let cell = self.alloc_with(|token| {
            let mut c = JsCell::blank(KIND_FUNCTION);
            c.proto = token.field(fn_proto);
            c.native_id = native_id;
            c.target = token.field(target);
            c
        })?;
        Ok(Val::from_cell(cell))
    }

    pub(super) fn sb_callback_target(&mut self, callee: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(fn_cell) = callee.cell else {
            return Err(host("callback callee missing"));
        };
        let target = self
            .scope
            .read_field(fn_cell, |c| &c.target)
            .map_err(fail_gc)?
            .ok_or_else(|| host("callback target missing"))?;
        Ok(Val::from_cell(target))
    }

    fn sb_promise_resolve(&mut self, val: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let ctor = Val::from_cell(self.promise_ctor);
        let resolve_fn = self.get_str(ctor, "resolve")?;
        self.call_value(resolve_fn, ctor, &[val], CallMode::Call)
    }

    pub(super) fn sb_promise_then(
        &mut self,
        val: Val<'gc>,
        on_fulfilled: Val<'gc>,
        on_rejected: Val<'gc>,
    ) -> Result<(), Fail<'gc>> {
        self.with_native_roots(|vm| {
            let ful_root = vm.root_native(on_fulfilled);
            let rej_root = vm.root_native(on_rejected);
            let p = vm.sb_promise_resolve(val)?;
            let p_root = vm.root_native(p);
            let then_fn = vm.get_str(p_root.get(vm), "then")?;
            let _ = vm.call_value(
                then_fn,
                p_root.get(vm),
                &[ful_root.get(vm), rej_root.get(vm)],
                CallMode::Call,
            )?;
            Ok(())
        })
    }

    pub(super) fn sb_make_type_error_val(&mut self, message: &str) -> Result<Val<'gc>, Fail<'gc>> {
        match self.type_error(message) {
            Fail::Throw(v) => Ok(v),
            Fail::Host(m) => Err(host(m)),
        }
    }

    fn sb_iter_result(&mut self, value: Val<'gc>, done: bool) -> Result<Val<'gc>, Fail<'gc>> {
        self.with_native_roots(|vm| {
            let val_root = vm.root_native(value);
            let obj = vm.new_object()?;
            let obj_root = vm.root_native(obj);
            vm.set_str(obj_root.get(vm), "value", val_root.get(vm), true)?;
            vm.set_str(obj_root.get(vm), "done", Val::bool(done), true)?;
            Ok(obj_root.get(vm))
        })
    }

    // --- Blob & File ---

    pub(crate) fn is_blob_value(&mut self, v: Val<'gc>) -> Result<bool, Fail<'gc>> {
        let Some(cell) = v.cell else {
            return Ok(false);
        };
        let brand = self.scope.get(cell).map_err(fail_gc)?.primitive_id;
        Ok(brand == BRAND_BLOB || brand == BRAND_FILE)
    }

    pub(crate) fn is_file_value(&mut self, v: Val<'gc>) -> Result<bool, Fail<'gc>> {
        let Some(cell) = v.cell else {
            return Ok(false);
        };
        Ok(self.scope.get(cell).map_err(fail_gc)?.primitive_id == BRAND_FILE)
    }

    fn blob_cell(&mut self, this: Val<'gc>) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        let brand = self.scope.get(cell).map_err(fail_gc)?.primitive_id;
        if brand != BRAND_BLOB && brand != BRAND_FILE {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(cell)
    }

    fn file_cell(&mut self, this: Val<'gc>) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.scope.get(cell).map_err(fail_gc)?.primitive_id != BRAND_FILE {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(cell)
    }

    fn file_prop(&mut self, this: Val<'gc>, key: &str) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.file_cell(this)?;
        self.get_str(Val::from_cell(cell), key)
    }

    pub(crate) fn blob_bytes_and_type(
        &mut self,
        v: Val<'gc>,
    ) -> Result<(Vec<u8>, String), Fail<'gc>> {
        let cell = self.blob_cell(v)?;
        let obj = Val::from_cell(cell);
        let u8_val = self.get_str(obj, "\0bytes")?;
        let bytes = if self.is_nullish(u8_val) {
            Vec::new()
        } else {
            self.text_codec_buffer_source(u8_val)?
        };
        let mime = self.string_property(obj, "\0type")?;
        Ok((bytes, mime))
    }

    pub(crate) fn alloc_blob_object(
        &mut self,
        bytes: Vec<u8>,
        mime_type: &str,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let proto = self.sb_proto(KEY_BLOB_PROTO)?;
        let cell = self.alloc_with(|token| {
            let mut c = JsCell::blank(KIND_ORDINARY);
            c.proto = token.field(proto);
            c.primitive_id = BRAND_BLOB;
            c
        })?;
        let norm_mime = normalize_blob_mime(mime_type);
        let mime_val = self.new_string(&norm_mime)?;
        let u8_arr = self.text_codec_new_uint8_array(bytes)?;
        self.def_val(
            cell,
            &PKey::Str("\0bytes".to_owned()),
            u8_arr,
            false,
            false,
            true,
        )?;
        self.def_val(
            cell,
            &PKey::Str("\0type".to_owned()),
            mime_val,
            false,
            false,
            true,
        )?;
        Ok(Val::from_cell(cell))
    }

    pub(crate) fn alloc_file_object(
        &mut self,
        bytes: Vec<u8>,
        name: &str,
        mime_type: &str,
        last_modified: f64,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let proto = self.sb_proto(KEY_FILE_PROTO)?;
        let cell = self.alloc_with(|token| {
            let mut c = JsCell::blank(KIND_ORDINARY);
            c.proto = token.field(proto);
            c.primitive_id = BRAND_FILE;
            c
        })?;
        let norm_mime = normalize_blob_mime(mime_type);
        let mime_val = self.new_string(&norm_mime)?;
        let name_val = self.new_string(name)?;
        let u8_arr = self.text_codec_new_uint8_array(bytes)?;
        self.def_val(
            cell,
            &PKey::Str("\0bytes".to_owned()),
            u8_arr,
            false,
            false,
            true,
        )?;
        self.def_val(
            cell,
            &PKey::Str("\0type".to_owned()),
            mime_val,
            false,
            false,
            true,
        )?;
        self.def_val(
            cell,
            &PKey::Str("\0name".to_owned()),
            name_val,
            false,
            false,
            true,
        )?;
        self.def_val(
            cell,
            &PKey::Str("\0lastModified".to_owned()),
            Val::number(last_modified),
            false,
            false,
            true,
        )?;
        Ok(Val::from_cell(cell))
    }

    fn parse_blob_property_bag(
        &mut self,
        options: Val<'gc>,
        has_options: bool,
    ) -> Result<(String, bool, Option<f64>), Fail<'gc>> {
        if !has_options || self.is_nullish(options) {
            return Ok((String::new(), false, None));
        }
        if !self.is_object(options)? {
            return Err(self.type_error("BlobPropertyBag must be an object"));
        }
        let mut native_endings = false;
        let endings_v = self.get_str(options, "endings")?;
        if !self.is_undefined(endings_v) {
            let e = self.to_string(endings_v)?;
            match e.as_str() {
                "transparent" => native_endings = false,
                "native" => native_endings = true,
                _ => {
                    return Err(self.type_error(&format!("Invalid BlobPropertyBag.endings '{e}'")));
                }
            }
        }
        let mut mime = String::new();
        let type_v = self.get_str(options, "type")?;
        if !self.is_undefined(type_v) {
            let raw_t = self.to_string(type_v)?;
            mime = normalize_blob_mime(&raw_t);
        }
        let mut last_mod = None;
        let lm_v = self.get_str(options, "lastModified")?;
        if !self.is_undefined(lm_v) {
            let n = self.to_number(lm_v)?;
            last_mod = Some(if n.is_finite() { n.trunc() } else { 0.0 });
        }
        Ok((mime, native_endings, last_mod))
    }

    fn blob_construct(
        &mut self,
        parts_arg: Val<'gc>,
        options_arg: Val<'gc>,
        arg_count: usize,
        new_target: Val<'gc>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !construct {
            return Err(self.type_error("Constructor Blob requires 'new'"));
        }
        // WebIDL converts blobParts sequence BEFORE options dictionary.
        let has_parts = arg_count >= 1 && !self.is_undefined(parts_arg);
        let raw_parts = if has_parts {
            let iter = self.get_iterator(parts_arg)?;
            let next = self.iter_next_method(iter)?;
            let mut items = Vec::new();
            while let Some(step) = self.iter_step_with(iter, next)? {
                items.push(step);
            }
            items
        } else {
            Vec::new()
        };
        let (mime, native_endings, _) =
            self.parse_blob_property_bag(options_arg, arg_count >= 2)?;
        let mut bytes = Vec::new();
        for part in raw_parts {
            if self.is_blob_value(part)? {
                let (b, _) = self.blob_bytes_and_type(part)?;
                bytes.extend_from_slice(&b);
            } else if let Some(cell) = part.cell
                && matches!(
                    self.kind(cell)?,
                    KIND_ARRAY_BUFFER
                        | KIND_SHARED_ARRAY_BUFFER
                        | KIND_TYPED_ARRAY
                        | KIND_DATA_VIEW
                )
            {
                bytes.extend_from_slice(&self.text_codec_buffer_source(part)?);
            } else {
                let s = self.to_string(part)?;
                if native_endings {
                    bytes.extend_from_slice(convert_native_endings(&s).as_bytes());
                } else {
                    bytes.extend_from_slice(s.as_bytes());
                }
            }
        }
        let blob = self.alloc_blob_object(bytes, &mime)?;
        apply_new_target(self, blob, new_target)
    }

    fn file_construct(
        &mut self,
        bits_arg: Val<'gc>,
        name_arg: Val<'gc>,
        options_arg: Val<'gc>,
        arg_count: usize,
        new_target: Val<'gc>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !construct {
            return Err(self.type_error("Constructor File requires 'new'"));
        }
        if arg_count < 2 {
            return Err(self.type_error(&format!(
                "2 arguments required, but only {arg_count} present"
            )));
        }
        let iter = self.get_iterator(bits_arg)?;
        let next = self.iter_next_method(iter)?;
        let mut raw_parts = Vec::new();
        while let Some(step) = self.iter_step_with(iter, next)? {
            raw_parts.push(step);
        }
        let file_name = self.to_string(name_arg)?;
        let (mime, native_endings, last_mod) =
            self.parse_blob_property_bag(options_arg, arg_count >= 3)?;
        let mut bytes = Vec::new();
        for part in raw_parts {
            if self.is_blob_value(part)? {
                let (b, _) = self.blob_bytes_and_type(part)?;
                bytes.extend_from_slice(&b);
            } else if let Some(cell) = part.cell
                && matches!(
                    self.kind(cell)?,
                    KIND_ARRAY_BUFFER
                        | KIND_SHARED_ARRAY_BUFFER
                        | KIND_TYPED_ARRAY
                        | KIND_DATA_VIEW
                )
            {
                bytes.extend_from_slice(&self.text_codec_buffer_source(part)?);
            } else {
                let s = self.to_string(part)?;
                if native_endings {
                    bytes.extend_from_slice(convert_native_endings(&s).as_bytes());
                } else {
                    bytes.extend_from_slice(s.as_bytes());
                }
            }
        }
        let default_now = (1_700_000_000_000.0 + self.performance.now_ms()).floor();
        let lm = last_mod.unwrap_or(default_now);
        let file = self.alloc_file_object(bytes, &file_name, &mime, lm)?;
        apply_new_target(self, file, new_target)
    }

    fn blob_size_getter(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let (bytes, _) = self.blob_bytes_and_type(this)?;
        Ok(Val::number(bytes.len() as f64))
    }

    fn blob_type_getter(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.blob_cell(this)?;
        self.get_str(Val::from_cell(cell), "\0type")
    }

    fn blob_slice(
        &mut self,
        this: Val<'gc>,
        start_arg: Val<'gc>,
        end_arg: Val<'gc>,
        ct_arg: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let (bytes, _) = self.blob_bytes_and_type(this)?;
        let size = bytes.len() as i64;
        let rel_start = if arg_count >= 1 && !self.is_undefined(start_arg) {
            let n = self.to_number(start_arg)?;
            if n.is_nan() {
                0
            } else {
                let t = n.trunc();
                if t < 0.0 {
                    (size as f64 + t).max(0.0) as i64
                } else {
                    (t.min(size as f64)) as i64
                }
            }
        } else {
            0
        };
        let rel_end = if arg_count >= 2 && !self.is_undefined(end_arg) {
            let n = self.to_number(end_arg)?;
            if n.is_nan() {
                0
            } else {
                let t = n.trunc();
                if t < 0.0 {
                    (size as f64 + t).max(0.0) as i64
                } else {
                    (t.min(size as f64)) as i64
                }
            }
        } else {
            size
        };
        let mime = if arg_count >= 3 && !self.is_undefined(ct_arg) {
            let s = self.to_string(ct_arg)?;
            normalize_blob_mime(&s)
        } else {
            String::new()
        };
        let span = (rel_end - rel_start).max(0) as usize;
        let s_idx = rel_start as usize;
        let sliced = bytes
            .get(s_idx..s_idx.saturating_add(span))
            .unwrap_or(&[])
            .to_vec();
        self.alloc_blob_object(sliced, &mime)
    }

    fn blob_consume(&mut self, this: Val<'gc>, mode: BlobConsume) -> Result<Val<'gc>, Fail<'gc>> {
        let promise = self.new_async_promise()?;
        let (bytes, _) = match self.blob_bytes_and_type(this) {
            Ok(pair) => pair,
            Err(Fail::Throw(err)) => {
                self.async_reject_result(promise, err)?;
                return Ok(Val::from_cell(promise));
            }
            Err(fail) => return Err(fail),
        };
        let val = match mode {
            BlobConsume::Text => {
                let stripped = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(&bytes);
                let text = String::from_utf8_lossy(stripped);
                self.new_string(&text)
            }
            BlobConsume::ArrayBuffer => self.alloc_array_buffer(bytes),
            BlobConsume::Bytes => self.text_codec_new_uint8_array(bytes),
        };
        match val {
            Ok(v) => self.async_resolve_result(promise, v)?,
            Err(Fail::Throw(err)) => self.async_reject_result(promise, err)?,
            Err(fail) => return Err(fail),
        }
        Ok(Val::from_cell(promise))
    }

    fn blob_stream(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let (bytes, _) = self.blob_bytes_and_type(this)?;
        self.alloc_readable_stream_from_bytes(bytes)
    }

    // --- URL.createObjectURL / revokeObjectURL ---

    fn url_create_object_url(
        &mut self,
        obj: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if arg_count == 0 || !self.is_blob_value(obj)? {
            return Err(self.type_error("URL.createObjectURL requires a Blob or File"));
        }
        let cache = self.sb_cache()?;
        let seq_val = self.get_str(cache, KEY_BLOB_URL_SEQ)?;
        let seq = self.as_number(seq_val).unwrap_or(0.0) as u64 + 1;
        self.set_str(cache, KEY_BLOB_URL_SEQ, Val::number(seq as f64), true)?;

        let base_cell = self
            .scope
            .handle_from_named_root::<JsCell>(URL_BASE_ROOT)
            .map_err(fail_gc)?;
        let base_text = self.scope.get(base_cell).map_err(fail_gc)?.text.clone();
        let origin_str = ParsedUrl::parse(&base_text)
            .ok()
            .map(|u| u.origin().serialize())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "null".to_owned());
        let blob_url = format!("blob:{origin_str}/ae-blob-{seq:08x}");

        let store = self.get_str(cache, KEY_BLOB_URL_STORE)?;
        self.set_str(store, &blob_url, obj, true)?;
        self.new_string(&blob_url)
    }

    fn url_revoke_object_url(
        &mut self,
        url_arg: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        let url_str = self.to_string(url_arg)?;
        let cache = self.sb_cache()?;
        let store = self.get_str(cache, KEY_BLOB_URL_STORE)?;
        if !self.is_nullish(store) {
            self.set_str(store, &url_str, Val::undef(), true)?;
        }
        Ok(Val::undef())
    }

    pub(crate) fn resolve_blob_url(
        &mut self,
        url: &str,
    ) -> Result<Option<(Vec<u8>, String)>, Fail<'gc>> {
        let without_frag = url.split('#').next().unwrap_or(url);
        if url.contains('#') {
            // WHATWG Fetch §4.2: blob URLs with fragments fail resolution in fetch.
            return Ok(None);
        }
        let cache = self.sb_cache()?;
        let store = self.get_str(cache, KEY_BLOB_URL_STORE)?;
        if self.is_nullish(store) {
            return Ok(None);
        }
        let entry = self.get_str(store, without_frag)?;
        if !self.is_blob_value(entry)? {
            return Ok(None);
        }
        Ok(Some(self.blob_bytes_and_type(entry)?))
    }

    // --- ReadableStream (WHATWG Streams §4) ---

    pub(crate) fn is_readable_stream_value(&mut self, v: Val<'gc>) -> Result<bool, Fail<'gc>> {
        let Some(cell) = v.cell else {
            return Ok(false);
        };
        Ok(self.scope.get(cell).map_err(fail_gc)?.primitive_id == BRAND_READABLE_STREAM)
    }

    fn rs_cell(&mut self, this: Val<'gc>) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.scope.get(cell).map_err(fail_gc)?.primitive_id != BRAND_READABLE_STREAM {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(cell)
    }

    fn rs_reader_cell(&mut self, this: Val<'gc>) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.scope.get(cell).map_err(fail_gc)?.primitive_id != BRAND_RS_DEFAULT_READER {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(cell)
    }

    fn rs_ctrl_cell(&mut self, this: Val<'gc>) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.scope.get(cell).map_err(fail_gc)?.primitive_id != BRAND_RS_DEFAULT_CTRL {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(cell)
    }

    pub(crate) fn readable_stream_is_disturbed(&mut self, v: Val<'gc>) -> Result<bool, Fail<'gc>> {
        if !self.is_readable_stream_value(v)? {
            return Ok(false);
        }
        let d = self.get_str(v, "\0disturbed")?;
        Ok(self.as_bool(d) == Some(true))
    }

    pub(crate) fn readable_stream_is_locked(&mut self, v: Val<'gc>) -> Result<bool, Fail<'gc>> {
        if !self.is_readable_stream_value(v)? {
            return Ok(false);
        }
        let r = self.get_str(v, "\0reader")?;
        Ok(!self.is_undefined(r))
    }

    pub(crate) fn readable_stream_is_disturbed_or_locked(
        &mut self,
        v: Val<'gc>,
    ) -> Result<bool, Fail<'gc>> {
        Ok(self.readable_stream_is_disturbed(v)? || self.readable_stream_is_locked(v)?)
    }

    fn alloc_blank_readable_stream(&mut self, hwm: f64) -> Result<(Val<'gc>, Val<'gc>), Fail<'gc>> {
        let rs_proto = self.sb_proto(KEY_RS_PROTO)?;
        let ctrl_proto = self.sb_proto(KEY_RS_CTRL_PROTO)?;
        let stream_cell = self.alloc_with(|token| {
            let mut c = JsCell::blank(KIND_ORDINARY);
            c.proto = token.field(rs_proto);
            c.primitive_id = BRAND_READABLE_STREAM;
            c
        })?;
        let ctrl_cell = self.alloc_with(|token| {
            let mut c = JsCell::blank(KIND_ORDINARY);
            c.proto = token.field(ctrl_proto);
            c.primitive_id = BRAND_RS_DEFAULT_CTRL;
            c
        })?;
        let stream = Val::from_cell(stream_cell);
        let ctrl = Val::from_cell(ctrl_cell);
        let state_str = self.new_string("readable")?;
        let queue = self.new_array()?;
        let read_reqs = self.new_array()?;
        self.def_val(
            stream_cell,
            &PKey::Str("\0state".to_owned()),
            state_str,
            true,
            false,
            true,
        )?;
        self.def_val(
            stream_cell,
            &PKey::Str("\0storedError".to_owned()),
            Val::undef(),
            true,
            false,
            true,
        )?;
        self.def_val(
            stream_cell,
            &PKey::Str("\0reader".to_owned()),
            Val::undef(),
            true,
            false,
            true,
        )?;
        self.def_val(
            stream_cell,
            &PKey::Str("\0controller".to_owned()),
            ctrl,
            true,
            false,
            true,
        )?;
        self.def_val(
            stream_cell,
            &PKey::Str("\0disturbed".to_owned()),
            Val::bool(false),
            true,
            false,
            true,
        )?;
        self.def_val(
            stream_cell,
            &PKey::Str("\0readRequests".to_owned()),
            read_reqs,
            true,
            false,
            true,
        )?;

        self.def_val(
            ctrl_cell,
            &PKey::Str("\0stream".to_owned()),
            stream,
            true,
            false,
            true,
        )?;
        self.def_val(
            ctrl_cell,
            &PKey::Str("\0queue".to_owned()),
            queue,
            true,
            false,
            true,
        )?;
        self.def_val(
            ctrl_cell,
            &PKey::Str("\0queueTotalSize".to_owned()),
            Val::number(0.0),
            true,
            false,
            true,
        )?;
        self.def_val(
            ctrl_cell,
            &PKey::Str("\0highWaterMark".to_owned()),
            Val::number(hwm),
            true,
            false,
            true,
        )?;
        self.def_val(
            ctrl_cell,
            &PKey::Str("\0sizeAlg".to_owned()),
            Val::undef(),
            true,
            false,
            true,
        )?;
        self.def_val(
            ctrl_cell,
            &PKey::Str("\0pullAlg".to_owned()),
            Val::undef(),
            true,
            false,
            true,
        )?;
        self.def_val(
            ctrl_cell,
            &PKey::Str("\0cancelAlg".to_owned()),
            Val::undef(),
            true,
            false,
            true,
        )?;
        self.def_val(
            ctrl_cell,
            &PKey::Str("\0sourceObj".to_owned()),
            Val::undef(),
            true,
            false,
            true,
        )?;
        self.def_val(
            ctrl_cell,
            &PKey::Str("\0started".to_owned()),
            Val::bool(false),
            true,
            false,
            true,
        )?;
        self.def_val(
            ctrl_cell,
            &PKey::Str("\0closeRequested".to_owned()),
            Val::bool(false),
            true,
            false,
            true,
        )?;
        self.def_val(
            ctrl_cell,
            &PKey::Str("\0pulling".to_owned()),
            Val::bool(false),
            true,
            false,
            true,
        )?;
        self.def_val(
            ctrl_cell,
            &PKey::Str("\0pullAgain".to_owned()),
            Val::bool(false),
            true,
            false,
            true,
        )?;
        Ok((stream, ctrl))
    }

    pub(crate) fn alloc_readable_stream_from_bytes(
        &mut self,
        bytes: Vec<u8>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let (stream, ctrl) = self.alloc_blank_readable_stream(1.0)?;
        self.set_str(ctrl, "\0started", Val::bool(true), true)?;
        if !bytes.is_empty() {
            let chunk = self.text_codec_new_uint8_array(bytes)?;
            let _ = self.rs_ctrl_enqueue(ctrl, chunk)?;
        }
        let _ = self.rs_ctrl_close(ctrl)?;
        Ok(stream)
    }

    pub(crate) fn readable_stream_error_now(
        &mut self,
        stream: Val<'gc>,
        reason: Val<'gc>,
    ) -> Result<(), Fail<'gc>> {
        if !self.is_readable_stream_value(stream)? {
            return Ok(());
        }
        self.rs_internal_error(stream, reason)
    }

    fn rs_construct(
        &mut self,
        source_arg: Val<'gc>,
        strategy_arg: Val<'gc>,
        arg_count: usize,
        new_target: Val<'gc>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !construct {
            return Err(self.type_error("Constructor ReadableStream requires 'new'"));
        }
        if arg_count >= 1 && self.is_null(source_arg) {
            return Err(self.type_error("UnderlyingSource cannot be null"));
        }
        let has_source = arg_count >= 1 && !self.is_undefined(source_arg);
        if has_source && !self.is_object(source_arg)? {
            return Err(self.type_error("UnderlyingSource must be an object"));
        }
        if arg_count >= 2 && self.is_null(strategy_arg) {
            return Err(self.type_error("QueuingStrategy cannot be null"));
        }
        let has_strategy = arg_count >= 2 && !self.is_undefined(strategy_arg);
        if has_strategy && !self.is_object(strategy_arg)? {
            return Err(self.type_error("QueuingStrategy must be an object"));
        }

        let mut is_bytes = false;
        let mut start_fn = Val::undef();
        let mut pull_fn = Val::undef();
        let mut cancel_fn = Val::undef();
        if has_source {
            let type_v = self.get_str(source_arg, "type")?;
            if !self.is_undefined(type_v) {
                let t = self.to_string(type_v)?;
                if t == "bytes" {
                    is_bytes = true;
                } else {
                    return Err(self.range_error(&format!("Invalid ReadableStream type '{t}'")));
                }
            }
            start_fn = self.get_str(source_arg, "start")?;
            if !self.is_undefined(start_fn) && !self.is_callable(start_fn)? {
                return Err(self.type_error("UnderlyingSource.start must be a function"));
            }
            pull_fn = self.get_str(source_arg, "pull")?;
            if !self.is_undefined(pull_fn) && !self.is_callable(pull_fn)? {
                return Err(self.type_error("UnderlyingSource.pull must be a function"));
            }
            cancel_fn = self.get_str(source_arg, "cancel")?;
            if !self.is_undefined(cancel_fn) && !self.is_callable(cancel_fn)? {
                return Err(self.type_error("UnderlyingSource.cancel must be a function"));
            }
        }

        let mut hwm = if is_bytes { 0.0 } else { 1.0 };
        let mut size_fn = Val::undef();
        if has_strategy {
            let hwm_v = self.get_str(strategy_arg, "highWaterMark")?;
            if !self.is_undefined(hwm_v) {
                hwm = self.to_number(hwm_v)?;
                if hwm.is_nan() || hwm < 0.0 {
                    return Err(self.range_error("Invalid highWaterMark"));
                }
            }
            size_fn = self.get_str(strategy_arg, "size")?;
            if !self.is_undefined(size_fn) {
                if is_bytes {
                    return Err(self.range_error("Byte stream cannot have strategy.size"));
                }
                if !self.is_callable(size_fn)? {
                    return Err(self.type_error("QueuingStrategy.size must be a function"));
                }
            }
        }

        let (stream, ctrl) = self.alloc_blank_readable_stream(hwm)?;
        let stream = apply_new_target(self, stream, new_target)?;
        self.set_str(ctrl, "\0stream", stream, true)?;
        if has_source {
            self.set_str(ctrl, "\0sourceObj", source_arg, true)?;
        }
        self.set_str(ctrl, "\0pullAlg", pull_fn, true)?;
        self.set_str(ctrl, "\0cancelAlg", cancel_fn, true)?;
        self.set_str(ctrl, "\0sizeAlg", size_fn, true)?;
        self.set_str(stream, "\0isBytes", Val::bool(is_bytes), true)?;

        let start_result = if !self.is_undefined(start_fn) {
            self.call_value(start_fn, source_arg, &[ctrl], CallMode::Call)?
        } else {
            Val::undef()
        };
        let Some(ctrl_cell) = ctrl.cell else {
            return Ok(stream);
        };
        let on_ful = self.sb_callback_fn(N_RS_START_FULFILLED, ctrl_cell)?;
        let on_rej = self.sb_callback_fn(N_RS_START_REJECTED, ctrl_cell)?;
        self.sb_promise_then(start_result, on_ful, on_rej)?;
        Ok(stream)
    }

    fn rs_on_start_fulfilled(&mut self, callee: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let ctrl = self.sb_callback_target(callee)?;
        self.set_str(ctrl, "\0started", Val::bool(true), true)?;
        self.set_str(ctrl, "\0pulling", Val::bool(false), true)?;
        self.set_str(ctrl, "\0pullAgain", Val::bool(false), true)?;
        self.rs_ctrl_call_pull_if_needed(ctrl)?;
        Ok(Val::undef())
    }

    fn rs_on_start_rejected(
        &mut self,
        callee: Val<'gc>,
        reason: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let ctrl = self.sb_callback_target(callee)?;
        let stream = self.get_str(ctrl, "\0stream")?;
        self.rs_internal_error(stream, reason)?;
        Ok(Val::undef())
    }

    fn rs_desired_size_num(&mut self, ctrl: Val<'gc>) -> Result<Option<f64>, Fail<'gc>> {
        let stream = self.get_str(ctrl, "\0stream")?;
        let state = self.string_property(stream, "\0state")?;
        match state.as_str() {
            "errored" => Ok(None),
            "closed" => Ok(Some(0.0)),
            _ => {
                let hwm = self.number_property(ctrl, "\0highWaterMark")?;
                let q_size = self.number_property(ctrl, "\0queueTotalSize")?;
                Ok(Some(hwm - q_size))
            }
        }
    }

    fn rs_should_call_pull(&mut self, ctrl: Val<'gc>) -> Result<bool, Fail<'gc>> {
        let stream = self.get_str(ctrl, "\0stream")?;
        if self.string_property(stream, "\0state")? != "readable" {
            return Ok(false);
        }
        let close_req = self.get_str(ctrl, "\0closeRequested")?;
        if self.as_bool(close_req) == Some(true) {
            return Ok(false);
        }
        let started = self.get_str(ctrl, "\0started")?;
        if self.as_bool(started) != Some(true) {
            return Ok(false);
        }
        let reader = self.get_str(stream, "\0reader")?;
        if !self.is_undefined(reader) {
            let reqs = self.get_str(stream, "\0readRequests")?;
            if self.length_of_array_like(reqs)? > 0.0 {
                return Ok(true);
            }
        }
        Ok(self.rs_desired_size_num(ctrl)?.is_some_and(|d| d > 0.0))
    }

    fn rs_ctrl_call_pull_if_needed(&mut self, ctrl: Val<'gc>) -> Result<(), Fail<'gc>> {
        self.with_native_roots(|vm| {
            let ctrl_root = vm.root_native(ctrl);
            if !vm.rs_should_call_pull(ctrl_root.get(vm))? {
                return Ok(());
            }
            let pulling = vm.get_str(ctrl_root.get(vm), "\0pulling")?;
            if vm.as_bool(pulling) == Some(true) {
                vm.set_str(ctrl_root.get(vm), "\0pullAgain", Val::bool(true), true)?;
                return Ok(());
            }
            vm.set_str(ctrl_root.get(vm), "\0pulling", Val::bool(true), true)?;
            let pull_fn = vm.get_str(ctrl_root.get(vm), "\0pullAlg")?;
            if vm.is_undefined(pull_fn) {
                vm.set_str(ctrl_root.get(vm), "\0pulling", Val::bool(false), true)?;
                return Ok(());
            }
            let src = vm.get_str(ctrl_root.get(vm), "\0sourceObj")?;
            let res = match vm.call_value(pull_fn, src, &[ctrl_root.get(vm)], CallMode::Call) {
                Ok(v) => v,
                Err(Fail::Throw(err)) => {
                    let err_root = vm.root_native(err);
                    let stream = vm.get_str(ctrl_root.get(vm), "\0stream")?;
                    vm.rs_internal_error(stream, err_root.get(vm))?;
                    return Ok(());
                }
                Err(fail) => return Err(fail),
            };
            let res_root = vm.root_native(res);
            let Some(ctrl_cell) = ctrl_root.get(vm).cell else {
                return Ok(());
            };
            let on_ful = vm.sb_callback_fn(N_RS_PULL_FULFILLED, ctrl_cell)?;
            let on_ful_root = vm.root_native(on_ful);
            let Some(ctrl_cell) = ctrl_root.get(vm).cell else {
                return Ok(());
            };
            let on_rej = vm.sb_callback_fn(N_RS_PULL_REJECTED, ctrl_cell)?;
            let on_rej_root = vm.root_native(on_rej);
            vm.sb_promise_then(res_root.get(vm), on_ful_root.get(vm), on_rej_root.get(vm))?;
            Ok(())
        })
    }

    fn rs_on_pull_fulfilled(&mut self, callee: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let ctrl = self.sb_callback_target(callee)?;
        self.set_str(ctrl, "\0pulling", Val::bool(false), true)?;
        let again = self.get_str(ctrl, "\0pullAgain")?;
        if self.as_bool(again) == Some(true) {
            self.set_str(ctrl, "\0pullAgain", Val::bool(false), true)?;
            self.rs_ctrl_call_pull_if_needed(ctrl)?;
        }
        Ok(Val::undef())
    }

    fn rs_on_pull_rejected(
        &mut self,
        callee: Val<'gc>,
        reason: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let ctrl = self.sb_callback_target(callee)?;
        let stream = self.get_str(ctrl, "\0stream")?;
        if self.string_property(stream, "\0state")? == "readable" {
            self.rs_internal_error(stream, reason)?;
        }
        Ok(Val::undef())
    }

    fn rs_array_shift(&mut self, arr: Val<'gc>) -> Result<Option<Val<'gc>>, Fail<'gc>> {
        let len = self.length_of_array_like(arr)? as usize;
        if len == 0 {
            return Ok(None);
        }
        let first = self.get_str(arr, "0")?;
        for idx in 1..len {
            let v = self.get_str(arr, &idx.to_string())?;
            self.set_str(arr, &(idx - 1).to_string(), v, true)?;
        }
        self.set_str(arr, "length", Val::number((len - 1) as f64), true)?;
        Ok(Some(first))
    }

    fn rs_internal_close(&mut self, stream: Val<'gc>) -> Result<(), Fail<'gc>> {
        if self.string_property(stream, "\0state")? != "readable" {
            return Ok(());
        }
        let closed_str = self.new_string("closed")?;
        self.set_str(stream, "\0state", closed_str, true)?;
        let reader = self.get_str(stream, "\0reader")?;
        if self.is_undefined(reader) {
            return Ok(());
        }
        let reqs = self.get_str(stream, "\0readRequests")?;
        while let Some(req_p) = self.rs_array_shift(reqs)? {
            if let Some(p_cell) = req_p.cell {
                let done_obj = self.sb_iter_result(Val::undef(), true)?;
                self.async_resolve_result(p_cell, done_obj)?;
            }
        }
        let closed_p = self.get_str(reader, "\0closedPromise")?;
        if let Some(cp_cell) = closed_p.cell {
            self.async_resolve_result(cp_cell, Val::undef())?;
        }
        Ok(())
    }

    fn rs_internal_error(&mut self, stream: Val<'gc>, err: Val<'gc>) -> Result<(), Fail<'gc>> {
        if self.string_property(stream, "\0state")? != "readable" {
            return Ok(());
        }
        let errored_str = self.new_string("errored")?;
        self.set_str(stream, "\0state", errored_str, true)?;
        self.set_str(stream, "\0storedError", err, true)?;
        let ctrl = self.get_str(stream, "\0controller")?;
        let fresh_q = self.new_array()?;
        self.set_str(ctrl, "\0queue", fresh_q, true)?;
        self.set_str(ctrl, "\0queueTotalSize", Val::number(0.0), true)?;

        let reader = self.get_str(stream, "\0reader")?;
        if self.is_undefined(reader) {
            return Ok(());
        }
        let reqs = self.get_str(stream, "\0readRequests")?;
        while let Some(req_p) = self.rs_array_shift(reqs)? {
            if let Some(p_cell) = req_p.cell {
                self.async_reject_result(p_cell, err)?;
            }
        }
        let closed_p = self.get_str(reader, "\0closedPromise")?;
        if let Some(cp_cell) = closed_p.cell {
            self.async_reject_result(cp_cell, err)?;
        }
        Ok(())
    }

    fn rs_internal_cancel(
        &mut self,
        stream: Val<'gc>,
        reason: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.with_native_roots(|vm| {
            let stream_root = vm.root_native(stream);
            let reason_root = vm.root_native(reason);
            vm.set_str(stream_root.get(vm), "\0disturbed", Val::bool(true), true)?;
            let state = vm.string_property(stream_root.get(vm), "\0state")?;
            if state == "closed" {
                let p = vm.new_async_promise()?;
                let p_root = vm.root_native(Val::from_cell(p));
                if let Some(p_cell) = p_root.get(vm).cell {
                    vm.async_resolve_result(p_cell, Val::undef())?;
                }
                return Ok(p_root.get(vm));
            }
            if state == "errored" {
                let p = vm.new_async_promise()?;
                let p_root = vm.root_native(Val::from_cell(p));
                let err = vm.get_str(stream_root.get(vm), "\0storedError")?;
                if let Some(p_cell) = p_root.get(vm).cell {
                    vm.async_reject_result(p_cell, err)?;
                }
                return Ok(p_root.get(vm));
            }
            vm.rs_internal_close(stream_root.get(vm))?;
            let ctrl = vm.get_str(stream_root.get(vm), "\0controller")?;
            let ctrl_root = vm.root_native(ctrl);
            let fresh_q = vm.new_array()?;
            vm.set_str(ctrl_root.get(vm), "\0queue", fresh_q, true)?;
            vm.set_str(
                ctrl_root.get(vm),
                "\0queueTotalSize",
                Val::number(0.0),
                true,
            )?;

            let out_p = vm.new_async_promise()?;
            let out_p_root = vm.root_native(Val::from_cell(out_p));
            let cancel_fn = vm.get_str(ctrl_root.get(vm), "\0cancelAlg")?;
            if vm.is_undefined(cancel_fn) {
                if let Some(p_cell) = out_p_root.get(vm).cell {
                    vm.async_resolve_result(p_cell, Val::undef())?;
                }
                return Ok(out_p_root.get(vm));
            }
            let src = vm.get_str(ctrl_root.get(vm), "\0sourceObj")?;
            let res = match vm.call_value(cancel_fn, src, &[reason_root.get(vm)], CallMode::Call) {
                Ok(v) => v,
                Err(Fail::Throw(err)) => {
                    if let Some(p_cell) = out_p_root.get(vm).cell {
                        vm.async_reject_result(p_cell, err)?;
                    }
                    return Ok(out_p_root.get(vm));
                }
                Err(fail) => return Err(fail),
            };
            let res_root = vm.root_native(res);
            let Some(out_cell) = out_p_root.get(vm).cell else {
                return Ok(out_p_root.get(vm));
            };
            let on_ful = vm.sb_callback_fn(N_RS_CANCEL_FULFILLED, out_cell)?;
            let on_ful_root = vm.root_native(on_ful);
            let Some(out_cell) = out_p_root.get(vm).cell else {
                return Ok(out_p_root.get(vm));
            };
            let on_rej = vm.sb_callback_fn(N_RS_CANCEL_REJECTED, out_cell)?;
            let on_rej_root = vm.root_native(on_rej);
            vm.sb_promise_then(res_root.get(vm), on_ful_root.get(vm), on_rej_root.get(vm))?;
            Ok(out_p_root.get(vm))
        })
    }

    fn rs_on_cancel_fulfilled(&mut self, callee: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let out_p = self.sb_callback_target(callee)?;
        if let Some(p_cell) = out_p.cell {
            self.async_resolve_result(p_cell, Val::undef())?;
        }
        Ok(Val::undef())
    }

    fn rs_on_cancel_rejected(
        &mut self,
        callee: Val<'gc>,
        reason: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let out_p = self.sb_callback_target(callee)?;
        if let Some(p_cell) = out_p.cell {
            self.async_reject_result(p_cell, reason)?;
        }
        Ok(Val::undef())
    }

    fn rs_locked_getter(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.rs_cell(this)?;
        Ok(Val::bool(
            self.readable_stream_is_locked(Val::from_cell(cell))?,
        ))
    }

    fn rs_cancel_method(
        &mut self,
        this: Val<'gc>,
        reason: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            let p = self.new_async_promise()?;
            let err = self.sb_make_type_error_val("Illegal invocation")?;
            self.async_reject_result(p, err)?;
            return Ok(Val::from_cell(p));
        };
        if self.scope.get(cell).map_err(fail_gc)?.primitive_id != BRAND_READABLE_STREAM {
            let p = self.new_async_promise()?;
            let err = self.sb_make_type_error_val("Illegal invocation")?;
            self.async_reject_result(p, err)?;
            return Ok(Val::from_cell(p));
        }
        let stream = Val::from_cell(cell);
        if self.readable_stream_is_locked(stream)? {
            let p = self.new_async_promise()?;
            let err = self.sb_make_type_error_val("Cannot cancel a locked ReadableStream")?;
            self.async_reject_result(p, err)?;
            return Ok(Val::from_cell(p));
        }
        self.rs_internal_cancel(stream, reason)
    }

    fn rs_get_reader(
        &mut self,
        this: Val<'gc>,
        options: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let _ = self.rs_cell(this)?;
        if arg_count >= 1 && !self.is_nullish(options) {
            if !self.is_object(options)? {
                return Err(self.type_error("ReadableStreamGetReaderOptions must be an object"));
            }
            let mode = self.get_str(options, "mode")?;
            if !self.is_undefined(mode) {
                let m = self.to_string(mode)?;
                return Err(self.type_error(&format!("Unsupported reader mode '{m}'")));
            }
        }
        let proto = self.sb_proto(KEY_RS_READER_PROTO)?;
        self.rs_acquire_default_reader(this, proto)
    }

    fn rs_acquire_default_reader(
        &mut self,
        stream: Val<'gc>,
        proto: Gc<'gc, JsCell>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let _ = self.rs_cell(stream)?;
        if self.readable_stream_is_locked(stream)? {
            return Err(self.type_error("ReadableStream is already locked to a reader"));
        }
        let reader_cell = self.alloc_with(|token| {
            let mut c = JsCell::blank(KIND_ORDINARY);
            c.proto = token.field(proto);
            c.primitive_id = BRAND_RS_DEFAULT_READER;
            c
        })?;
        let reader = Val::from_cell(reader_cell);
        let closed_p = self.new_async_promise()?;
        let state = self.string_property(stream, "\0state")?;
        if state == "closed" {
            self.async_resolve_result(closed_p, Val::undef())?;
        } else if state == "errored" {
            let err = self.get_str(stream, "\0storedError")?;
            self.async_reject_result(closed_p, err)?;
        }
        self.def_val(
            reader_cell,
            &PKey::Str("\0stream".to_owned()),
            stream,
            true,
            false,
            true,
        )?;
        self.def_val(
            reader_cell,
            &PKey::Str("\0closedPromise".to_owned()),
            Val::from_cell(closed_p),
            true,
            false,
            true,
        )?;
        self.set_str(stream, "\0reader", reader, true)?;
        Ok(reader)
    }

    fn rs_reader_construct(
        &mut self,
        stream_arg: Val<'gc>,
        arg_count: usize,
        new_target: Val<'gc>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !construct {
            return Err(self.type_error("Constructor ReadableStreamDefaultReader requires 'new'"));
        }
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        let proto = self.sb_proto(KEY_RS_READER_PROTO)?;
        let reader = self.rs_acquire_default_reader(stream_arg, proto)?;
        let reader = apply_new_target(self, reader, new_target)?;
        self.set_str(stream_arg, "\0reader", reader, true)?;
        Ok(reader)
    }

    fn rs_reader_closed_getter(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            let p = self.new_async_promise()?;
            let err = self.sb_make_type_error_val("Illegal invocation")?;
            self.async_reject_result(p, err)?;
            return Ok(Val::from_cell(p));
        };
        if self.scope.get(cell).map_err(fail_gc)?.primitive_id != BRAND_RS_DEFAULT_READER {
            let p = self.new_async_promise()?;
            let err = self.sb_make_type_error_val("Illegal invocation")?;
            self.async_reject_result(p, err)?;
            return Ok(Val::from_cell(p));
        }
        self.get_str(Val::from_cell(cell), "\0closedPromise")
    }

    fn rs_reader_cancel(
        &mut self,
        this: Val<'gc>,
        reason: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            let p = self.new_async_promise()?;
            let err = self.sb_make_type_error_val("Illegal invocation")?;
            self.async_reject_result(p, err)?;
            return Ok(Val::from_cell(p));
        };
        if self.scope.get(cell).map_err(fail_gc)?.primitive_id != BRAND_RS_DEFAULT_READER {
            let p = self.new_async_promise()?;
            let err = self.sb_make_type_error_val("Illegal invocation")?;
            self.async_reject_result(p, err)?;
            return Ok(Val::from_cell(p));
        }
        let stream = self.get_str(Val::from_cell(cell), "\0stream")?;
        if self.is_undefined(stream) {
            let p = self.new_async_promise()?;
            let err = self.sb_make_type_error_val("Reader is not attached to a stream")?;
            self.async_reject_result(p, err)?;
            return Ok(Val::from_cell(p));
        }
        self.rs_internal_cancel(stream, reason)
    }

    fn rs_reader_read(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.with_native_roots(|vm| {
            let this_root = vm.root_native(this);
            let p = vm.new_async_promise()?;
            let p_root = vm.root_native(Val::from_cell(p));
            let Some(cell) = this_root.get(vm).cell else {
                let err = vm.sb_make_type_error_val("Illegal invocation")?;
                if let Some(p_cell) = p_root.get(vm).cell {
                    vm.async_reject_result(p_cell, err)?;
                }
                return Ok(p_root.get(vm));
            };
            if vm.scope.get(cell).map_err(fail_gc)?.primitive_id != BRAND_RS_DEFAULT_READER {
                let err = vm.sb_make_type_error_val("Illegal invocation")?;
                if let Some(p_cell) = p_root.get(vm).cell {
                    vm.async_reject_result(p_cell, err)?;
                }
                return Ok(p_root.get(vm));
            }
            let stream = vm.get_str(this_root.get(vm), "\0stream")?;
            if vm.is_undefined(stream) {
                let err = vm.sb_make_type_error_val("Reader has released its lock")?;
                if let Some(p_cell) = p_root.get(vm).cell {
                    vm.async_reject_result(p_cell, err)?;
                }
                return Ok(p_root.get(vm));
            }
            let stream_root = vm.root_native(stream);
            vm.set_str(stream_root.get(vm), "\0disturbed", Val::bool(true), true)?;
            let state = vm.string_property(stream_root.get(vm), "\0state")?;
            if state == "closed" {
                let res = vm.sb_iter_result(Val::undef(), true)?;
                if let Some(p_cell) = p_root.get(vm).cell {
                    vm.async_resolve_result(p_cell, res)?;
                }
                return Ok(p_root.get(vm));
            }
            if state == "errored" {
                let err = vm.get_str(stream_root.get(vm), "\0storedError")?;
                if let Some(p_cell) = p_root.get(vm).cell {
                    vm.async_reject_result(p_cell, err)?;
                }
                return Ok(p_root.get(vm));
            }
            let ctrl = vm.get_str(stream_root.get(vm), "\0controller")?;
            let ctrl_root = vm.root_native(ctrl);
            let queue = vm.get_str(ctrl_root.get(vm), "\0queue")?;
            let queue_root = vm.root_native(queue);
            if let Some(entry) = vm.rs_array_shift(queue_root.get(vm))? {
                let entry_root = vm.root_native(entry);
                let chunk = vm.get_str(entry_root.get(vm), "0")?;
                let chunk_root = vm.root_native(chunk);
                let c_size = vm.number_property(entry_root.get(vm), "1")?;
                let prev_total = vm.number_property(ctrl_root.get(vm), "\0queueTotalSize")?;
                vm.set_str(
                    ctrl_root.get(vm),
                    "\0queueTotalSize",
                    Val::number((prev_total - c_size).max(0.0)),
                    true,
                )?;
                let close_req = vm.get_str(ctrl_root.get(vm), "\0closeRequested")?;
                let q_empty = vm.length_of_array_like(queue_root.get(vm))? == 0.0;
                if vm.as_bool(close_req) == Some(true) && q_empty {
                    vm.rs_internal_close(stream_root.get(vm))?;
                } else {
                    vm.rs_ctrl_call_pull_if_needed(ctrl_root.get(vm))?;
                }
                let res = vm.sb_iter_result(chunk_root.get(vm), false)?;
                if let Some(p_cell) = p_root.get(vm).cell {
                    vm.async_resolve_result(p_cell, res)?;
                }
                return Ok(p_root.get(vm));
            }
            let reqs = vm.get_str(stream_root.get(vm), "\0readRequests")?;
            vm.array_push_val(reqs, p_root.get(vm))?;
            vm.rs_ctrl_call_pull_if_needed(ctrl_root.get(vm))?;
            Ok(p_root.get(vm))
        })
    }

    fn rs_reader_release_lock(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.rs_reader_cell(this)?;
        let reader = Val::from_cell(cell);
        let stream = self.get_str(reader, "\0stream")?;
        if self.is_undefined(stream) {
            return Ok(Val::undef());
        }
        let reqs = self.get_str(stream, "\0readRequests")?;
        let release_err = self.sb_make_type_error_val("Reader lock was released")?;
        while let Some(req_p) = self.rs_array_shift(reqs)? {
            if let Some(p_cell) = req_p.cell {
                self.async_reject_result(p_cell, release_err)?;
            }
        }
        let state = self.string_property(stream, "\0state")?;
        if state == "readable" {
            let old_cp = self.get_str(reader, "\0closedPromise")?;
            if let Some(cp_cell) = old_cp.cell {
                self.async_reject_result(cp_cell, release_err)?;
            }
        } else {
            let new_cp = self.new_async_promise()?;
            self.async_reject_result(new_cp, release_err)?;
            self.set_str(reader, "\0closedPromise", Val::from_cell(new_cp), true)?;
        }
        self.set_str(stream, "\0reader", Val::undef(), true)?;
        self.set_str(reader, "\0stream", Val::undef(), true)?;
        Ok(Val::undef())
    }

    // --- ReadableStreamDefaultController ---

    fn rs_ctrl_desired_size(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.rs_ctrl_cell(this)?;
        match self.rs_desired_size_num(Val::from_cell(cell))? {
            Some(n) => Ok(Val::number(n)),
            None => Ok(Val::null()),
        }
    }

    fn rs_ctrl_can_close_or_enqueue(&mut self, ctrl: Val<'gc>) -> Result<bool, Fail<'gc>> {
        let close_req = self.get_str(ctrl, "\0closeRequested")?;
        if self.as_bool(close_req) == Some(true) {
            return Ok(false);
        }
        let stream = self.get_str(ctrl, "\0stream")?;
        Ok(self.string_property(stream, "\0state")? == "readable")
    }

    fn rs_ctrl_close(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.rs_ctrl_cell(this)?;
        let ctrl = Val::from_cell(cell);
        if !self.rs_ctrl_can_close_or_enqueue(ctrl)? {
            return Err(self.type_error("Cannot close a closed or errored ReadableStream"));
        }
        self.set_str(ctrl, "\0closeRequested", Val::bool(true), true)?;
        let queue = self.get_str(ctrl, "\0queue")?;
        if self.length_of_array_like(queue)? == 0.0 {
            let stream = self.get_str(ctrl, "\0stream")?;
            self.rs_internal_close(stream)?;
        }
        Ok(Val::undef())
    }

    fn rs_ctrl_enqueue(&mut self, this: Val<'gc>, chunk: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.rs_ctrl_cell(this)?;
        let ctrl = Val::from_cell(cell);
        if !self.rs_ctrl_can_close_or_enqueue(ctrl)? {
            return Err(self.type_error("Cannot enqueue into a closed or errored ReadableStream"));
        }
        let stream = self.get_str(ctrl, "\0stream")?;
        let reader = self.get_str(stream, "\0reader")?;
        if !self.is_undefined(reader) {
            let reqs = self.get_str(stream, "\0readRequests")?;
            if let Some(req_p) = self.rs_array_shift(reqs)? {
                if let Some(p_cell) = req_p.cell {
                    let res = self.sb_iter_result(chunk, false)?;
                    self.async_resolve_result(p_cell, res)?;
                }
                self.rs_ctrl_call_pull_if_needed(ctrl)?;
                return Ok(Val::undef());
            }
        }
        let mut chunk_size = 1.0;
        let size_fn = self.get_str(ctrl, "\0sizeAlg")?;
        if !self.is_undefined(size_fn) {
            match self.call_value(size_fn, Val::undef(), &[chunk], CallMode::Call) {
                Ok(sv) => match self.to_number(sv) {
                    Ok(n) if !n.is_nan() && n >= 0.0 && n.is_finite() => chunk_size = n,
                    Ok(_) => {
                        let range_err = match self.range_error("Invalid chunk size") {
                            Fail::Throw(e) => e,
                            Fail::Host(m) => return Err(host(m)),
                        };
                        self.rs_internal_error(stream, range_err)?;
                        return Err(Fail::Throw(range_err));
                    }
                    Err(Fail::Throw(err)) => {
                        self.rs_internal_error(stream, err)?;
                        return Err(Fail::Throw(err));
                    }
                    Err(fail) => return Err(fail),
                },
                Err(Fail::Throw(err)) => {
                    self.rs_internal_error(stream, err)?;
                    return Err(Fail::Throw(err));
                }
                Err(fail) => return Err(fail),
            }
        }
        let entry = self.new_array()?;
        self.set_str(entry, "0", chunk, true)?;
        self.set_str(entry, "1", Val::number(chunk_size), true)?;
        let queue = self.get_str(ctrl, "\0queue")?;
        self.array_push_val(queue, entry)?;
        let prev_total = self.number_property(ctrl, "\0queueTotalSize")?;
        self.set_str(
            ctrl,
            "\0queueTotalSize",
            Val::number(prev_total + chunk_size),
            true,
        )?;
        self.rs_ctrl_call_pull_if_needed(ctrl)?;
        Ok(Val::undef())
    }

    fn rs_ctrl_error(&mut self, this: Val<'gc>, err: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.rs_ctrl_cell(this)?;
        let stream = self.get_str(Val::from_cell(cell), "\0stream")?;
        self.rs_internal_error(stream, err)?;
        Ok(Val::undef())
    }

    // --- ReadableStream.tee() ---

    pub(crate) fn rs_tee(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let _ = self.rs_cell(this)?;
        let reader_proto = self.sb_proto(KEY_RS_READER_PROTO)?;
        let reader = self.rs_acquire_default_reader(this, reader_proto)?;

        let (b1, c1) = self.alloc_blank_readable_stream(1.0)?;
        let (b2, c2) = self.alloc_blank_readable_stream(1.0)?;
        let state = self.new_object()?;
        self.set_str(state, "stream", this, true)?;
        self.set_str(state, "reader", reader, true)?;
        self.set_str(state, "b1", b1, true)?;
        self.set_str(state, "b2", b2, true)?;
        self.set_str(state, "c1", c1, true)?;
        self.set_str(state, "c2", c2, true)?;
        self.set_str(state, "reading", Val::bool(false), true)?;
        self.set_str(state, "readAgain", Val::bool(false), true)?;
        self.set_str(state, "canceled1", Val::bool(false), true)?;
        self.set_str(state, "canceled2", Val::bool(false), true)?;
        self.set_str(state, "reason1", Val::undef(), true)?;
        self.set_str(state, "reason2", Val::undef(), true)?;
        let cancel_p = self.new_async_promise()?;
        self.set_str(state, "cancelPromise", Val::from_cell(cancel_p), true)?;

        let Some(state_cell) = state.cell else {
            return Err(host("tee state missing"));
        };
        let pull_cb = self.sb_callback_fn(N_RS_TEE_PULL, state_cell)?;
        let cancel_1 = self.sb_callback_fn(N_RS_TEE_CANCEL_1, state_cell)?;
        let cancel_2 = self.sb_callback_fn(N_RS_TEE_CANCEL_2, state_cell)?;
        self.set_str(c1, "\0pullAlg", pull_cb, true)?;
        self.set_str(c1, "\0cancelAlg", cancel_1, true)?;
        self.set_str(c1, "\0started", Val::bool(true), true)?;
        self.set_str(c2, "\0pullAlg", pull_cb, true)?;
        self.set_str(c2, "\0cancelAlg", cancel_2, true)?;
        self.set_str(c2, "\0started", Val::bool(true), true)?;

        let out = self.new_array()?;
        self.set_str(out, "0", b1, true)?;
        self.set_str(out, "1", b2, true)?;
        Ok(out)
    }

    /// `ReadableStream.prototype.pipeThrough(transform, options)` (WHATWG Streams §4.2.4).
    fn rs_pipe_through(
        &mut self,
        this: Val<'gc>,
        transform: Val<'gc>,
        options: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let _ = self.rs_cell(this)?;
        if !self.is_object(transform)? {
            return Err(self.type_error("pipeThrough transform must be an object"));
        }
        self.with_native_roots(|vm| {
            let this_root = vm.root_native(this);
            let transform_root = vm.root_native(transform);
            let options_root = vm.root_native(options);
            let readable = vm.get_str(transform_root.get(vm), "readable")?;
            let readable_root = vm.root_native(readable);
            let writable = vm.get_str(transform_root.get(vm), "writable")?;
            let writable_root = vm.root_native(writable);
            if !vm.is_object(readable_root.get(vm))? || !vm.is_object(writable_root.get(vm))? {
                return Err(
                    vm.type_error("pipeThrough transform must have readable and writable streams")
                );
            }
            let existing_reader = vm.get_str(this_root.get(vm), "\0reader")?;
            if !vm.is_undefined(existing_reader) {
                return Err(vm.type_error("ReadableStream is locked"));
            }
            let locked_w = vm.get_str(writable_root.get(vm), "locked")?;
            if vm.to_boolean(locked_w)? {
                return Err(vm.type_error("WritableStream is locked"));
            }
            let _ = vm.rs_pipe_to(
                this_root.get(vm),
                writable_root.get(vm),
                options_root.get(vm),
            )?;
            Ok(readable_root.get(vm))
        })
    }

    fn sb_type_error_val(&mut self, msg: &str) -> Result<Val<'gc>, Fail<'gc>> {
        match self.type_error(msg) {
            Fail::Throw(val) => Ok(val),
            other => Err(other),
        }
    }

    pub(super) fn sb_reject_type_error(&mut self, msg: &str) -> Result<Val<'gc>, Fail<'gc>> {
        self.with_native_roots(|vm| {
            let err = vm.sb_type_error_val(msg)?;
            let err_root = vm.root_native(err);
            let p = vm.new_async_promise()?;
            let p_root = vm.root_native(Val::from_cell(p));
            if let Some(p_cell) = p_root.get(vm).cell {
                vm.async_reject_result(p_cell, err_root.get(vm))?;
            }
            Ok(p_root.get(vm))
        })
    }

    /// `ReadableStream.prototype.pipeTo(destination, options)` (WHATWG Streams §4.2.4).
    fn rs_pipe_to(
        &mut self,
        this: Val<'gc>,
        destination: Val<'gc>,
        options: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let _ = self.rs_cell(this)?;
        if !self.is_object(destination)? {
            return self.sb_reject_type_error("pipeTo destination must be a WritableStream");
        }
        self.with_native_roots(|vm| {
            let this_root = vm.root_native(this);
            let dest_root = vm.root_native(destination);
            let options_root = vm.root_native(options);
            let existing_reader = vm.get_str(this_root.get(vm), "\0reader")?;
            if !vm.is_undefined(existing_reader) {
                return vm.sb_reject_type_error("ReadableStream is locked");
            }
            let locked_w = vm.get_str(dest_root.get(vm), "locked")?;
            if vm.to_boolean(locked_w)? {
                return vm.sb_reject_type_error("WritableStream is locked");
            }
            let (prevent_close, prevent_abort, prevent_cancel) =
                if vm.is_object(options_root.get(vm))? {
                    let pc = vm.get_str(options_root.get(vm), "preventClose")?;
                    let prevent_close = vm.to_boolean(pc)?;
                    let pa = vm.get_str(options_root.get(vm), "preventAbort")?;
                    let prevent_abort = vm.to_boolean(pa)?;
                    let px = vm.get_str(options_root.get(vm), "preventCancel")?;
                    let prevent_cancel = vm.to_boolean(px)?;
                    (prevent_close, prevent_abort, prevent_cancel)
                } else {
                    (false, false, false)
                };
            let get_writer = vm.get_str(dest_root.get(vm), "getWriter")?;
            if !vm.is_callable(get_writer)? {
                return vm.sb_reject_type_error("pipeTo destination has no getWriter method");
            }
            let writer = vm.call_value(get_writer, dest_root.get(vm), &[], CallMode::Call)?;
            let writer_root = vm.root_native(writer);
            let reader = vm.rs_get_reader(this_root.get(vm), Val::undef(), 0)?;
            let reader_root = vm.root_native(reader);
            let done_p = vm.new_async_promise()?;
            let done_root = vm.root_native(Val::from_cell(done_p));
            let state = vm.new_object()?;
            let state_root = vm.root_native(state);
            vm.set_str(state_root.get(vm), "reader", reader_root.get(vm), true)?;
            vm.set_str(state_root.get(vm), "writer", writer_root.get(vm), true)?;
            vm.set_str(state_root.get(vm), "donePromise", done_root.get(vm), true)?;
            vm.set_str(
                state_root.get(vm),
                "preventClose",
                Val::bool(prevent_close),
                true,
            )?;
            vm.set_str(
                state_root.get(vm),
                "preventAbort",
                Val::bool(prevent_abort),
                true,
            )?;
            vm.set_str(
                state_root.get(vm),
                "preventCancel",
                Val::bool(prevent_cancel),
                true,
            )?;
            vm.rs_pipe_pump_next(state_root.get(vm))?;
            Ok(done_root.get(vm))
        })
    }

    fn rs_pipe_pump_next(&mut self, state: Val<'gc>) -> Result<(), Fail<'gc>> {
        self.with_native_roots(|vm| {
            let state_root = vm.root_native(state);
            let reader = vm.get_str(state_root.get(vm), "reader")?;
            let read_p = vm.rs_reader_read(reader)?;
            let read_p_root = vm.root_native(read_p);
            let Some(state_cell) = state_root.get(vm).cell else {
                return Ok(());
            };
            let on_ful = vm.sb_callback_fn(N_RS_PIPE_STEP_FULFILLED, state_cell)?;
            let on_ful_root = vm.root_native(on_ful);
            let Some(state_cell) = state_root.get(vm).cell else {
                return Ok(());
            };
            let on_rej = vm.sb_callback_fn(N_RS_PIPE_STEP_REJECTED, state_cell)?;
            let on_rej_root = vm.root_native(on_rej);
            vm.sb_promise_then(
                read_p_root.get(vm),
                on_ful_root.get(vm),
                on_rej_root.get(vm),
            )?;
            Ok(())
        })
    }

    fn rs_pipe_release_locks(&mut self, state: Val<'gc>) -> Result<(), Fail<'gc>> {
        self.with_native_roots(|vm| {
            let state_root = vm.root_native(state);
            let reader = vm.get_str(state_root.get(vm), "reader")?;
            let _ = vm.rs_reader_release_lock(reader);
            let writer = vm.get_str(state_root.get(vm), "writer")?;
            let writer_root = vm.root_native(writer);
            let rel = vm.get_str(writer_root.get(vm), "releaseLock")?;
            if vm.is_callable(rel)? {
                let _ = vm.call_value(rel, writer_root.get(vm), &[], CallMode::Call);
            }
            Ok(())
        })
    }

    fn rs_on_pipe_step_fulfilled(
        &mut self,
        callee: Val<'gc>,
        result: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.with_native_roots(|vm| {
            let callee_root = vm.root_native(callee);
            let result_root = vm.root_native(result);
            let state = vm.sb_callback_target(callee_root.get(vm))?;
            let state_root = vm.root_native(state);
            let done_v = vm.get_str(result_root.get(vm), "done")?;
            let done = vm.to_boolean(done_v)?;
            let writer = vm.get_str(state_root.get(vm), "writer")?;
            let writer_root = vm.root_native(writer);
            if done {
                let prevent_close = vm.get_str(state_root.get(vm), "preventClose")?;
                if vm.as_bool(prevent_close) != Some(true) {
                    let close_fn = vm.get_str(writer_root.get(vm), "close")?;
                    if vm.is_callable(close_fn)? {
                        let _ = vm.call_value(close_fn, writer_root.get(vm), &[], CallMode::Call);
                    }
                }
                vm.rs_pipe_release_locks(state_root.get(vm))?;
                let done_p = vm.get_str(state_root.get(vm), "donePromise")?;
                if let Some(p_cell) = done_p.cell {
                    vm.async_resolve_result(p_cell, Val::undef())?;
                }
                return Ok(Val::undef());
            }
            let chunk = vm.get_str(result_root.get(vm), "value")?;
            let chunk_root = vm.root_native(chunk);
            let write_fn = vm.get_str(writer_root.get(vm), "write")?;
            if !vm.is_callable(write_fn)? {
                let err = vm.sb_type_error_val("writer.write is not a function")?;
                return vm.rs_on_pipe_write_rejected(callee_root.get(vm), err);
            }
            let write_res = match vm.call_value(
                write_fn,
                writer_root.get(vm),
                &[chunk_root.get(vm)],
                CallMode::Call,
            ) {
                Ok(v) => v,
                Err(Fail::Throw(err)) => {
                    return vm.rs_on_pipe_write_rejected(callee_root.get(vm), err);
                }
                Err(fail) => return Err(fail),
            };
            let write_res_root = vm.root_native(write_res);
            let Some(state_cell) = state_root.get(vm).cell else {
                return Ok(Val::undef());
            };
            let on_ful = vm.sb_callback_fn(N_RS_PIPE_WRITE_FULFILLED, state_cell)?;
            let on_ful_root = vm.root_native(on_ful);
            let Some(state_cell) = state_root.get(vm).cell else {
                return Ok(Val::undef());
            };
            let on_rej = vm.sb_callback_fn(N_RS_PIPE_WRITE_REJECTED, state_cell)?;
            let on_rej_root = vm.root_native(on_rej);
            vm.sb_promise_then(
                write_res_root.get(vm),
                on_ful_root.get(vm),
                on_rej_root.get(vm),
            )?;
            Ok(Val::undef())
        })
    }

    fn rs_on_pipe_step_rejected(
        &mut self,
        callee: Val<'gc>,
        reason: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.with_native_roots(|vm| {
            let state = vm.sb_callback_target(callee)?;
            let state_root = vm.root_native(state);
            let reason_root = vm.root_native(reason);
            let prevent_abort = vm.get_str(state_root.get(vm), "preventAbort")?;
            if vm.as_bool(prevent_abort) != Some(true) {
                let writer = vm.get_str(state_root.get(vm), "writer")?;
                let writer_root = vm.root_native(writer);
                let abort_fn = vm.get_str(writer_root.get(vm), "abort")?;
                if vm.is_callable(abort_fn)? {
                    let _ = vm.call_value(
                        abort_fn,
                        writer_root.get(vm),
                        &[reason_root.get(vm)],
                        CallMode::Call,
                    );
                }
            }
            vm.rs_pipe_release_locks(state_root.get(vm))?;
            let done_p = vm.get_str(state_root.get(vm), "donePromise")?;
            if let Some(p_cell) = done_p.cell {
                vm.async_reject_result(p_cell, reason_root.get(vm))?;
            }
            Ok(Val::undef())
        })
    }

    fn rs_on_pipe_write_fulfilled(&mut self, callee: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let state = self.sb_callback_target(callee)?;
        self.rs_pipe_pump_next(state)?;
        Ok(Val::undef())
    }

    fn rs_on_pipe_write_rejected(
        &mut self,
        callee: Val<'gc>,
        reason: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.with_native_roots(|vm| {
            let state = vm.sb_callback_target(callee)?;
            let state_root = vm.root_native(state);
            let reason_root = vm.root_native(reason);
            let prevent_cancel = vm.get_str(state_root.get(vm), "preventCancel")?;
            if vm.as_bool(prevent_cancel) != Some(true) {
                let reader = vm.get_str(state_root.get(vm), "reader")?;
                let _ = vm.rs_reader_cancel(reader, reason_root.get(vm));
            }
            vm.rs_pipe_release_locks(state_root.get(vm))?;
            let done_p = vm.get_str(state_root.get(vm), "donePromise")?;
            if let Some(p_cell) = done_p.cell {
                vm.async_reject_result(p_cell, reason_root.get(vm))?;
            }
            Ok(Val::undef())
        })
    }

    fn rs_on_tee_pull(&mut self, callee: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let state = self.sb_callback_target(callee)?;
        let reading = self.get_str(state, "reading")?;
        if self.as_bool(reading) == Some(true) {
            self.set_str(state, "readAgain", Val::bool(true), true)?;
            return Ok(Val::undef());
        }
        self.set_str(state, "reading", Val::bool(true), true)?;
        let reader = self.get_str(state, "reader")?;
        let read_p = self.rs_reader_read(reader)?;
        if let Some(state_cell) = state.cell {
            let on_ful = self.sb_callback_fn(N_RS_TEE_READ_FULFILLED, state_cell)?;
            let on_rej = self.sb_callback_fn(N_RS_TEE_READ_REJECTED, state_cell)?;
            self.sb_promise_then(read_p, on_ful, on_rej)?;
        }
        Ok(Val::undef())
    }

    fn rs_on_tee_read_fulfilled(
        &mut self,
        callee: Val<'gc>,
        result: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let state = self.sb_callback_target(callee)?;
        self.set_str(state, "reading", Val::bool(false), true)?;
        let done_v = self.get_str(result, "done")?;
        let done = self.to_boolean(done_v)?;
        let value = self.get_str(result, "value")?;
        let c1_flag = self.get_str(state, "canceled1")?;
        let c2_flag = self.get_str(state, "canceled2")?;
        let c1 = self.get_str(state, "c1")?;
        let c2 = self.get_str(state, "c2")?;
        if done {
            if self.as_bool(c1_flag) != Some(true) {
                let _ = self.rs_ctrl_close(c1);
            }
            if self.as_bool(c2_flag) != Some(true) {
                let _ = self.rs_ctrl_close(c2);
            }
            if self.as_bool(c1_flag) != Some(true) || self.as_bool(c2_flag) != Some(true) {
                let cp = self.get_str(state, "cancelPromise")?;
                if let Some(cp_cell) = cp.cell {
                    self.async_resolve_result(cp_cell, Val::undef())?;
                }
            }
            return Ok(Val::undef());
        }
        if self.as_bool(c1_flag) != Some(true) {
            let _ = self.rs_ctrl_enqueue(c1, value);
        }
        if self.as_bool(c2_flag) != Some(true) {
            let _ = self.rs_ctrl_enqueue(c2, value);
        }
        let again = self.get_str(state, "readAgain")?;
        if self.as_bool(again) == Some(true) {
            self.set_str(state, "readAgain", Val::bool(false), true)?;
            let _ = self.rs_on_tee_pull(callee)?;
        }
        Ok(Val::undef())
    }

    fn rs_on_tee_read_rejected(
        &mut self,
        callee: Val<'gc>,
        reason: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let state = self.sb_callback_target(callee)?;
        self.set_str(state, "reading", Val::bool(false), true)?;
        let b1 = self.get_str(state, "b1")?;
        let b2 = self.get_str(state, "b2")?;
        self.rs_internal_error(b1, reason)?;
        self.rs_internal_error(b2, reason)?;
        Ok(Val::undef())
    }

    fn rs_on_tee_cancel(
        &mut self,
        callee: Val<'gc>,
        reason: Val<'gc>,
        first: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let state = self.sb_callback_target(callee)?;
        if first {
            self.set_str(state, "canceled1", Val::bool(true), true)?;
            self.set_str(state, "reason1", reason, true)?;
        } else {
            self.set_str(state, "canceled2", Val::bool(true), true)?;
            self.set_str(state, "reason2", reason, true)?;
        }
        let c1 = self.get_str(state, "canceled1")?;
        let c2 = self.get_str(state, "canceled2")?;
        let cancel_p = self.get_str(state, "cancelPromise")?;
        if self.as_bool(c1) == Some(true) && self.as_bool(c2) == Some(true) {
            let composite = self.new_array()?;
            let r1 = self.get_str(state, "reason1")?;
            let r2 = self.get_str(state, "reason2")?;
            self.set_str(composite, "0", r1, true)?;
            self.set_str(composite, "1", r2, true)?;
            let stream = self.get_str(state, "stream")?;
            let res = self.rs_internal_cancel(stream, composite)?;
            if let Some(cp_cell) = cancel_p.cell {
                let on_ful = self.sb_callback_fn(N_RS_CANCEL_FULFILLED, cp_cell)?;
                let on_rej = self.sb_callback_fn(N_RS_CANCEL_REJECTED, cp_cell)?;
                self.sb_promise_then(res, on_ful, on_rej)?;
            }
        }
        Ok(cancel_p)
    }

    // --- ReadableStream.values() / [Symbol.asyncIterator] ---

    fn rs_values(
        &mut self,
        this: Val<'gc>,
        options: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let _ = self.rs_cell(this)?;
        let mut prevent_cancel = false;
        if arg_count >= 1 && !self.is_nullish(options) {
            if !self.is_object(options)? {
                return Err(self.type_error("ReadableStreamIteratorOptions must be an object"));
            }
            let pc = self.get_str(options, "preventCancel")?;
            prevent_cancel = self.to_boolean(pc)?;
        }
        let reader_proto = self.sb_proto(KEY_RS_READER_PROTO)?;
        let reader = self.rs_acquire_default_reader(this, reader_proto)?;
        let iter_proto = self.sb_proto(KEY_RS_ASYNC_ITER_PROTO)?;
        let cell = self.alloc_with(|token| {
            let mut c = JsCell::blank(KIND_ORDINARY);
            c.proto = token.field(iter_proto);
            c.primitive_id = BRAND_RS_ASYNC_ITER;
            c
        })?;
        self.def_val(
            cell,
            &PKey::Str("\0reader".to_owned()),
            reader,
            true,
            false,
            true,
        )?;
        self.def_val(
            cell,
            &PKey::Str("\0preventCancel".to_owned()),
            Val::bool(prevent_cancel),
            true,
            false,
            true,
        )?;
        self.def_val(
            cell,
            &PKey::Str("\0finished".to_owned()),
            Val::bool(false),
            true,
            false,
            true,
        )?;
        Ok(Val::from_cell(cell))
    }

    fn rs_iter_next(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let p = self.new_async_promise()?;
        let Some(cell) = this.cell else {
            let err = self.sb_make_type_error_val("Illegal invocation")?;
            self.async_reject_result(p, err)?;
            return Ok(Val::from_cell(p));
        };
        if self.scope.get(cell).map_err(fail_gc)?.primitive_id != BRAND_RS_ASYNC_ITER {
            let err = self.sb_make_type_error_val("Illegal invocation")?;
            self.async_reject_result(p, err)?;
            return Ok(Val::from_cell(p));
        }
        let iter_obj = Val::from_cell(cell);
        let finished = self.get_str(iter_obj, "\0finished")?;
        if self.as_bool(finished) == Some(true) {
            let done_res = self.sb_iter_result(Val::undef(), true)?;
            self.async_resolve_result(p, done_res)?;
            return Ok(Val::from_cell(p));
        }
        let reader = self.get_str(iter_obj, "\0reader")?;
        let read_p = self.rs_reader_read(reader)?;
        let ctx = self.new_object()?;
        self.set_str(ctx, "iter", iter_obj, true)?;
        self.set_str(ctx, "promise", Val::from_cell(p), true)?;
        if let Some(ctx_cell) = ctx.cell {
            let on_ful = self.sb_callback_fn(N_RS_ITER_STEP_FULFILLED, ctx_cell)?;
            let on_rej = self.sb_callback_fn(N_RS_ITER_STEP_REJECTED, ctx_cell)?;
            self.sb_promise_then(read_p, on_ful, on_rej)?;
        }
        Ok(Val::from_cell(p))
    }

    fn rs_on_iter_step_fulfilled(
        &mut self,
        callee: Val<'gc>,
        res: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let ctx = self.sb_callback_target(callee)?;
        let iter_obj = self.get_str(ctx, "iter")?;
        let out_p = self.get_str(ctx, "promise")?;
        let done_v = self.get_str(res, "done")?;
        if self.to_boolean(done_v)? {
            self.set_str(iter_obj, "\0finished", Val::bool(true), true)?;
            let reader = self.get_str(iter_obj, "\0reader")?;
            let _ = self.rs_reader_release_lock(reader);
        }
        if let Some(p_cell) = out_p.cell {
            self.async_resolve_result(p_cell, res)?;
        }
        Ok(Val::undef())
    }

    fn rs_on_iter_step_rejected(
        &mut self,
        callee: Val<'gc>,
        err: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let ctx = self.sb_callback_target(callee)?;
        let iter_obj = self.get_str(ctx, "iter")?;
        let out_p = self.get_str(ctx, "promise")?;
        self.set_str(iter_obj, "\0finished", Val::bool(true), true)?;
        let reader = self.get_str(iter_obj, "\0reader")?;
        let _ = self.rs_reader_release_lock(reader);
        if let Some(p_cell) = out_p.cell {
            self.async_reject_result(p_cell, err)?;
        }
        Ok(Val::undef())
    }

    fn rs_iter_return(&mut self, this: Val<'gc>, value: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let p = self.new_async_promise()?;
        let Some(cell) = this.cell else {
            let err = self.sb_make_type_error_val("Illegal invocation")?;
            self.async_reject_result(p, err)?;
            return Ok(Val::from_cell(p));
        };
        if self.scope.get(cell).map_err(fail_gc)?.primitive_id != BRAND_RS_ASYNC_ITER {
            let err = self.sb_make_type_error_val("Illegal invocation")?;
            self.async_reject_result(p, err)?;
            return Ok(Val::from_cell(p));
        }
        let iter_obj = Val::from_cell(cell);
        let finished = self.get_str(iter_obj, "\0finished")?;
        let reader = self.get_str(iter_obj, "\0reader")?;
        self.set_str(iter_obj, "\0finished", Val::bool(true), true)?;
        if self.as_bool(finished) == Some(true) {
            let done_res = self.sb_iter_result(value, true)?;
            self.async_resolve_result(p, done_res)?;
            return Ok(Val::from_cell(p));
        }
        let pc = self.get_str(iter_obj, "\0preventCancel")?;
        if self.as_bool(pc) == Some(true) {
            let _ = self.rs_reader_release_lock(reader);
            let done_res = self.sb_iter_result(value, true)?;
            self.async_resolve_result(p, done_res)?;
            return Ok(Val::from_cell(p));
        }
        let cancel_p = self.rs_reader_cancel(reader, value)?;
        let _ = self.rs_reader_release_lock(reader);
        let ctx = self.new_object()?;
        self.set_str(ctx, "promise", Val::from_cell(p), true)?;
        self.set_str(ctx, "value", value, true)?;
        if let Some(ctx_cell) = ctx.cell {
            let on_ful = self.sb_callback_fn(N_RS_ITER_RETURN_DONE, ctx_cell)?;
            let on_rej = self.sb_callback_fn(N_RS_CANCEL_REJECTED, p)?;
            self.sb_promise_then(cancel_p, on_ful, on_rej)?;
        }
        Ok(Val::from_cell(p))
    }

    fn rs_on_iter_return_done(&mut self, callee: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let ctx = self.sb_callback_target(callee)?;
        let out_p = self.get_str(ctx, "promise")?;
        let value = self.get_str(ctx, "value")?;
        if let Some(p_cell) = out_p.cell {
            let done_res = self.sb_iter_result(value, true)?;
            self.async_resolve_result(p_cell, done_res)?;
        }
        Ok(Val::undef())
    }

    // --- ReadableStream.from(anyIterable) ---

    fn rs_from_static(
        &mut self,
        async_iterable: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if arg_count == 0 || self.is_nullish(async_iterable) {
            return Err(
                self.type_error("ReadableStream.from requires an iterable or async iterable")
            );
        }
        let async_method = self.get(
            async_iterable,
            PKey::Sym(SYM_ASYNC_ITERATOR),
            async_iterable,
        )?;
        let iter = if !self.is_nullish(async_method) {
            if !self.is_callable(async_method)? {
                return Err(self.type_error("Symbol.asyncIterator is not callable"));
            }
            self.call_value(async_method, async_iterable, &[], CallMode::Call)?
        } else {
            self.get_iterator(async_iterable)?
        };
        if !self.is_object(iter)? {
            return Err(self.type_error("Iterator must be an object"));
        }
        let next_method = self.get_str(iter, "next")?;
        let (stream, ctrl) = self.alloc_blank_readable_stream(0.0)?;
        let ctx = self.new_object()?;
        self.set_str(ctx, "iter", iter, true)?;
        self.set_str(ctx, "next", next_method, true)?;
        self.set_str(ctx, "ctrl", ctrl, true)?;
        if let Some(ctx_cell) = ctx.cell {
            let pull_cb = self.sb_callback_fn(N_RS_FROM_PULL, ctx_cell)?;
            self.set_str(ctrl, "\0pullAlg", pull_cb, true)?;
        }
        self.set_str(ctrl, "\0started", Val::bool(true), true)?;
        Ok(stream)
    }

    fn rs_on_from_pull(&mut self, callee: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let ctx = self.sb_callback_target(callee)?;
        let iter = self.get_str(ctx, "iter")?;
        let next_fn = self.get_str(ctx, "next")?;
        let step = self.call_value(next_fn, iter, &[], CallMode::Call)?;
        let out_p = self.new_async_promise()?;
        let step_ctx = self.new_object()?;
        let ctrl = self.get_str(ctx, "ctrl")?;
        self.set_str(step_ctx, "ctrl", ctrl, true)?;
        self.set_str(step_ctx, "promise", Val::from_cell(out_p), true)?;
        if let Some(sc_cell) = step_ctx.cell {
            let on_ful = self.sb_callback_fn(N_RS_FROM_NEXT_FULFILLED, sc_cell)?;
            let on_rej = self.sb_callback_fn(N_RS_FROM_NEXT_REJECTED, sc_cell)?;
            self.sb_promise_then(step, on_ful, on_rej)?;
        }
        Ok(Val::from_cell(out_p))
    }

    fn rs_on_from_next_fulfilled(
        &mut self,
        callee: Val<'gc>,
        res: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let ctx = self.sb_callback_target(callee)?;
        let ctrl = self.get_str(ctx, "ctrl")?;
        let out_p = self.get_str(ctx, "promise")?;
        if !self.is_object(res)? {
            let err = self.sb_make_type_error_val("Iterator result must be an object")?;
            if let Some(p_cell) = out_p.cell {
                self.async_reject_result(p_cell, err)?;
            }
            return Ok(Val::undef());
        }
        let done_v = self.get_str(res, "done")?;
        if self.to_boolean(done_v)? {
            let _ = self.rs_ctrl_close(ctrl);
        } else {
            let val = self.get_str(res, "value")?;
            let _ = self.rs_ctrl_enqueue(ctrl, val);
        }
        if let Some(p_cell) = out_p.cell {
            self.async_resolve_result(p_cell, Val::undef())?;
        }
        Ok(Val::undef())
    }

    fn rs_on_from_next_rejected(
        &mut self,
        callee: Val<'gc>,
        err: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let ctx = self.sb_callback_target(callee)?;
        let out_p = self.get_str(ctx, "promise")?;
        if let Some(p_cell) = out_p.cell {
            self.async_reject_result(p_cell, err)?;
        }
        Ok(Val::undef())
    }

    // --- Async byte-stream consumption for Fetch Body mixin ---

    /// Reads all `Uint8Array` chunks from `stream` via a default reader and
    /// resolves the returned promise with a concatenated `Uint8Array`.
    pub(crate) fn readable_stream_consume_bytes_promise(
        &mut self,
        stream: Val<'gc>,
    ) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let out_p = self.new_async_promise()?;
        let reader_proto = self.sb_proto(KEY_RS_READER_PROTO)?;
        let reader = match self.rs_acquire_default_reader(stream, reader_proto) {
            Ok(r) => r,
            Err(Fail::Throw(err)) => {
                self.async_reject_result(out_p, err)?;
                return Ok(out_p);
            }
            Err(fail) => return Err(fail),
        };
        let chunks = self.new_array()?;
        let ctx = self.new_object()?;
        self.set_str(ctx, "reader", reader, true)?;
        self.set_str(ctx, "chunks", chunks, true)?;
        self.set_str(ctx, "promise", Val::from_cell(out_p), true)?;
        self.rs_consume_pump_next(ctx)?;
        Ok(out_p)
    }

    fn rs_consume_pump_next(&mut self, ctx: Val<'gc>) -> Result<(), Fail<'gc>> {
        let reader = self.get_str(ctx, "reader")?;
        let read_p = self.rs_reader_read(reader)?;
        if let Some(ctx_cell) = ctx.cell {
            let on_ful = self.sb_callback_fn(N_RS_CONSUME_STEP_FULFILLED, ctx_cell)?;
            let on_rej = self.sb_callback_fn(N_RS_CONSUME_STEP_REJECTED, ctx_cell)?;
            self.sb_promise_then(read_p, on_ful, on_rej)?;
        }
        Ok(())
    }

    fn rs_on_consume_step_fulfilled(
        &mut self,
        callee: Val<'gc>,
        res: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let ctx = self.sb_callback_target(callee)?;
        let chunks = self.get_str(ctx, "chunks")?;
        let out_p = self.get_str(ctx, "promise")?;
        let done_v = self.get_str(res, "done")?;
        if self.to_boolean(done_v)? {
            let count = self.length_of_array_like(chunks)? as usize;
            let mut total = Vec::new();
            for idx in 0..count {
                let c = self.get_str(chunks, &idx.to_string())?;
                total.extend_from_slice(&self.text_codec_buffer_source(c)?);
            }
            let u8_arr = self.text_codec_new_uint8_array(total)?;
            if let Some(p_cell) = out_p.cell {
                self.async_resolve_result(p_cell, u8_arr)?;
            }
            return Ok(Val::undef());
        }
        let chunk = self.get_str(res, "value")?;
        let is_u8 = if let Some(cell) = chunk.cell {
            let state = self.scope.get(cell).map_err(fail_gc)?;
            state.kind == KIND_TYPED_ARRAY && state.primitive_id == EL_UINT8
        } else {
            false
        };
        if !is_u8 {
            let err = self.sb_make_type_error_val("ReadableStream chunk must be a Uint8Array")?;
            return self.rs_on_consume_step_rejected(callee, err);
        }
        // WHATWG Streams §4.9.2: copy each chunk before reading again.
        // A producer can reuse the same view for the next pull.
        let bytes = match self.text_codec_buffer_source(chunk) {
            Ok(bytes) => bytes,
            Err(Fail::Throw(err)) => return self.rs_on_consume_step_rejected(callee, err),
            Err(fail) => return Err(fail),
        };
        let snapshot = self.text_codec_new_uint8_array(bytes)?;
        self.array_push_val(chunks, snapshot)?;
        self.rs_consume_pump_next(ctx)?;
        Ok(Val::undef())
    }

    fn rs_on_consume_step_rejected(
        &mut self,
        callee: Val<'gc>,
        err: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let ctx = self.sb_callback_target(callee)?;
        let out_p = self.get_str(ctx, "promise")?;
        if let Some(p_cell) = out_p.cell {
            self.async_reject_result(p_cell, err)?;
        }
        Ok(Val::undef())
    }

    // --- Navigator helpers ---

    // The virtual clipboard belongs to this realm. It has no access to the
    // system clipboard or other documents.
    fn navigator_clipboard_write(&mut self, text_arg: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let p = self.new_async_promise()?;
        let s = match self.to_string(text_arg) {
            Ok(s) => s,
            Err(Fail::Throw(err)) => {
                self.async_reject_result(p, err)?;
                return Ok(Val::from_cell(p));
            }
            Err(fail) => return Err(fail),
        };
        let cache = self.sb_cache()?;
        let sv = self.new_string(&s)?;
        self.set_str(cache, "\0clipboardText", sv, true)?;
        self.async_resolve_result(p, Val::undef())?;
        Ok(Val::from_cell(p))
    }

    fn navigator_clipboard_read(&mut self) -> Result<Val<'gc>, Fail<'gc>> {
        let p = self.new_async_promise()?;
        let cache = self.sb_cache()?;
        let v = self.get_str(cache, "\0clipboardText")?;
        let out = if self.is_undefined(v) {
            self.new_string("")?
        } else {
            v
        };
        self.async_resolve_result(p, out)?;
        Ok(Val::from_cell(p))
    }
}

#[cfg(test)]
mod tests {
    use super::super::dom_traversal_test_host::TraversalDom;
    use crate::{Realm, VmError, test_config};

    #[test]
    fn response_stream_requires_unsigned_byte_chunks() -> Result<(), VmError> {
        let mut realm = Realm::with_config(test_config())?;
        realm.install_dom(Box::new(TraversalDom::new()))?;
        realm.eval(
            "var results = [];
             for (const view of [new Uint8Array([65]), new Uint16Array([65])]) {
                 const stream = new ReadableStream({
                     start(c) { c.enqueue(view); c.close(); }
                 });
                 new Response(stream).text().then(
                     text => results.push(text),
                     error => results.push(error instanceof TypeError)
                 );
             }",
        )?;
        assert_eq!(realm.eval("results.sort().join(',')")?.value, "A,true");
        Ok(())
    }

    #[test]
    fn consuming_locks_the_body_but_allows_a_replacement() -> Result<(), VmError> {
        let mut realm = Realm::with_config(test_config())?;
        realm.install_dom(Box::new(TraversalDom::new()))?;
        realm.eval(
            "var req = new Request('https://example.org/', {method: 'POST', body: 'first'});
             var original, replacement;
             req.text().then(text => original = text);
             var locked = req.body.locked;
             new Request(req, {body: 'second'}).text().then(text => replacement = text);",
        )?;
        assert_eq!(
            realm
                .eval("[locked, original, replacement].join(',')")?
                .value,
            "true,first,second"
        );
        Ok(())
    }

    #[test]
    fn beacon_requires_http_and_a_transport() -> Result<(), VmError> {
        let mut realm = Realm::with_config(test_config())?;
        realm.install_dom(Box::new(TraversalDom::new()))?;
        assert_eq!(
            realm
                .eval("navigator.sendBeacon('https://example.org/', 'text')")?
                .value,
            "false"
        );
        assert_eq!(
            realm.eval("try { navigator.sendBeacon('data:,foo'); } catch (e) { e instanceof TypeError; }")?.value,
            "true"
        );
        Ok(())
    }
}
