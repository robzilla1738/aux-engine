//! WHATWG Streams writable/transform interfaces and queuing strategies:
//! `WritableStream`, `WritableStreamDefaultWriter`,
//! `WritableStreamDefaultController`, `TransformStream`,
//! `TransformStreamDefaultController`, `CountQueuingStrategy`, and
//! `ByteLengthQueuingStrategy`.
//!
//! Spec: WHATWG Streams §§5–7 (`WritableStream`, `TransformStream`,
//! `ByteLengthQueuingStrategy`, `CountQueuingStrategy`).

use ae_gc::{Gc, GcError, GcScope};

use super::exec_run::fail_gc;
use super::streams_blob::proto_with_tag;
use super::{CallMode, Fail, Interp, Val, host};
use crate::cell::{JsCell, KIND_ORDINARY};
use crate::native::{apply_new_target, def_accessor_pair, def_gc, make_fn};

// Native IDs reserved in the unused 3300..=3350 range (between
// N_DOM_IMG_HEIGHT_SET = 3244 and N_CSSOM_BASE = 3400).
pub(crate) const N_WS_BASE: u32 = 3300;
const N_WS_CTOR: u32 = 3300;
const N_WS_LOCKED: u32 = 3301;
const N_WS_ABORT: u32 = 3302;
const N_WS_CLOSE: u32 = 3303;
const N_WS_GET_WRITER: u32 = 3304;

const N_WS_WRITER_CTOR: u32 = 3305;
const N_WS_WRITER_CLOSED: u32 = 3306;
const N_WS_WRITER_DESIRED_SIZE: u32 = 3307;
const N_WS_WRITER_READY: u32 = 3308;
const N_WS_WRITER_ABORT: u32 = 3309;
const N_WS_WRITER_CLOSE: u32 = 3310;
const N_WS_WRITER_RELEASE_LOCK: u32 = 3311;
const N_WS_WRITER_WRITE: u32 = 3312;

const N_WS_CTRL_CTOR: u32 = 3313;
const N_WS_CTRL_SIGNAL: u32 = 3314;
const N_WS_CTRL_ERROR: u32 = 3315;

const N_TS_CTOR: u32 = 3316;
const N_TS_READABLE: u32 = 3317;
const N_TS_WRITABLE: u32 = 3318;

const N_TS_CTRL_CTOR: u32 = 3319;
const N_TS_CTRL_DESIRED_SIZE: u32 = 3320;
const N_TS_CTRL_ENQUEUE: u32 = 3321;
const N_TS_CTRL_ERROR: u32 = 3322;
const N_TS_CTRL_TERMINATE: u32 = 3323;

const N_TS_SOURCE_START: u32 = 3324;
const N_TS_SOURCE_CANCEL: u32 = 3325;
const N_TS_SINK_WRITE: u32 = 3326;
const N_TS_SINK_CLOSE: u32 = 3327;
const N_TS_SINK_ABORT: u32 = 3328;
const N_TS_FLUSH_FULFILLED: u32 = 3329;
const N_TS_FLUSH_REJECTED: u32 = 3330;

const N_WS_WRITE_FULFILLED: u32 = 3331;
const N_WS_WRITE_REJECTED: u32 = 3332;
const N_WS_CLOSE_FULFILLED: u32 = 3333;
const N_WS_CLOSE_REJECTED: u32 = 3334;
const N_WS_ABORT_FULFILLED: u32 = 3335;
const N_WS_ABORT_REJECTED: u32 = 3336;
const N_WS_START_REJECTED: u32 = 3337;

const N_COUNT_QS_CTOR: u32 = 3338;
const N_COUNT_QS_HWM: u32 = 3339;
const N_COUNT_QS_SIZE: u32 = 3340;
const N_BYTE_QS_CTOR: u32 = 3341;
const N_BYTE_QS_HWM: u32 = 3342;
const N_BYTE_QS_SIZE: u32 = 3343;
pub(crate) const N_WS_LAST: u32 = 3343;

const BRAND_WRITABLE_STREAM: u32 = 0x5753_5452;
const BRAND_WS_WRITER: u32 = 0x5753_5752;
const BRAND_WS_CTRL: u32 = 0x5753_4354;
const BRAND_TRANSFORM_STREAM: u32 = 0x5453_5452;
const BRAND_TS_CTRL: u32 = 0x5453_4354;
const BRAND_COUNT_QS: u32 = 0x4351_5354;
const BRAND_BYTE_QS: u32 = 0x4251_5354;

const KEY_WS_PROTO: &str = "\0wsProto";
const KEY_WS_WRITER_PROTO: &str = "\0wsWriterProto";
const KEY_WS_CTRL_PROTO: &str = "\0wsCtrlProto";
const KEY_TS_PROTO: &str = "\0tsProto";
const KEY_TS_CTRL_PROTO: &str = "\0tsCtrlProto";
const KEY_COUNT_QS_PROTO: &str = "\0countQsProto";
const KEY_BYTE_QS_PROTO: &str = "\0byteQsProto";

pub(crate) const fn owns(id: u32) -> bool {
    id >= N_WS_BASE && id <= N_WS_LAST
}

/// Installs `WritableStream`, `WritableStreamDefaultWriter`,
/// `WritableStreamDefaultController`, `TransformStream`,
/// `TransformStreamDefaultController`, `CountQueuingStrategy`, and
/// `ByteLengthQueuingStrategy`.
#[allow(clippy::too_many_lines)]
pub(crate) fn install<'gc>(
    scope: &mut GcScope<'gc>,
    global: Gc<'gc, JsCell>,
    cache: Gc<'gc, JsCell>,
    object_proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
) -> Result<(), GcError> {
    // 1. WritableStream (WHATWG Streams §5.2)
    let ws_proto = proto_with_tag(scope, object_proto, string_proto, "WritableStream")?;
    let ws_locked = make_fn(scope, "get locked", 0, N_WS_LOCKED, function_proto, false)?;
    def_accessor_pair(scope, ws_proto, "locked", Some(ws_locked), None)?;
    for (name, len, id) in [
        ("abort", 0, N_WS_ABORT),
        ("close", 0, N_WS_CLOSE),
        ("getWriter", 0, N_WS_GET_WRITER),
    ] {
        let f = make_fn(scope, name, len, id, function_proto, false)?;
        def_gc(scope, ws_proto, name, f, true, true, true)?;
    }
    let ws_ctor = make_fn(scope, "WritableStream", 0, N_WS_CTOR, function_proto, true)?;
    def_gc(scope, ws_ctor, "prototype", ws_proto, false, false, false)?;
    def_gc(scope, ws_proto, "constructor", ws_ctor, true, false, true)?;
    def_gc(scope, global, "WritableStream", ws_ctor, true, false, true)?;
    def_gc(scope, cache, KEY_WS_PROTO, ws_proto, false, false, false)?;

    // 2. WritableStreamDefaultWriter (WHATWG Streams §5.4)
    let writer_proto = proto_with_tag(
        scope,
        object_proto,
        string_proto,
        "WritableStreamDefaultWriter",
    )?;
    for (name, id) in [
        ("closed", N_WS_WRITER_CLOSED),
        ("desiredSize", N_WS_WRITER_DESIRED_SIZE),
        ("ready", N_WS_WRITER_READY),
    ] {
        let g = make_fn(scope, &format!("get {name}"), 0, id, function_proto, false)?;
        def_accessor_pair(scope, writer_proto, name, Some(g), None)?;
    }
    for (name, len, id) in [
        ("abort", 0, N_WS_WRITER_ABORT),
        ("close", 0, N_WS_WRITER_CLOSE),
        ("releaseLock", 0, N_WS_WRITER_RELEASE_LOCK),
        ("write", 0, N_WS_WRITER_WRITE),
    ] {
        let f = make_fn(scope, name, len, id, function_proto, false)?;
        def_gc(scope, writer_proto, name, f, true, true, true)?;
    }
    let writer_ctor = make_fn(
        scope,
        "WritableStreamDefaultWriter",
        1,
        N_WS_WRITER_CTOR,
        function_proto,
        true,
    )?;
    def_gc(
        scope,
        writer_ctor,
        "prototype",
        writer_proto,
        false,
        false,
        false,
    )?;
    def_gc(
        scope,
        writer_proto,
        "constructor",
        writer_ctor,
        true,
        false,
        true,
    )?;
    def_gc(
        scope,
        global,
        "WritableStreamDefaultWriter",
        writer_ctor,
        true,
        false,
        true,
    )?;
    def_gc(
        scope,
        cache,
        KEY_WS_WRITER_PROTO,
        writer_proto,
        false,
        false,
        false,
    )?;

    // 3. WritableStreamDefaultController (WHATWG Streams §5.5)
    let ws_ctrl_proto = proto_with_tag(
        scope,
        object_proto,
        string_proto,
        "WritableStreamDefaultController",
    )?;
    let sig_get = make_fn(
        scope,
        "get signal",
        0,
        N_WS_CTRL_SIGNAL,
        function_proto,
        false,
    )?;
    def_accessor_pair(scope, ws_ctrl_proto, "signal", Some(sig_get), None)?;
    let ws_err = make_fn(scope, "error", 0, N_WS_CTRL_ERROR, function_proto, false)?;
    def_gc(scope, ws_ctrl_proto, "error", ws_err, true, true, true)?;
    let ws_ctrl_ctor = make_fn(
        scope,
        "WritableStreamDefaultController",
        0,
        N_WS_CTRL_CTOR,
        function_proto,
        true,
    )?;
    def_gc(
        scope,
        ws_ctrl_ctor,
        "prototype",
        ws_ctrl_proto,
        false,
        false,
        false,
    )?;
    def_gc(
        scope,
        ws_ctrl_proto,
        "constructor",
        ws_ctrl_ctor,
        true,
        false,
        true,
    )?;
    def_gc(
        scope,
        global,
        "WritableStreamDefaultController",
        ws_ctrl_ctor,
        true,
        false,
        true,
    )?;
    def_gc(
        scope,
        cache,
        KEY_WS_CTRL_PROTO,
        ws_ctrl_proto,
        false,
        false,
        false,
    )?;

    // 4. TransformStream (WHATWG Streams §6.2)
    let ts_proto = proto_with_tag(scope, object_proto, string_proto, "TransformStream")?;
    for (name, id) in [("readable", N_TS_READABLE), ("writable", N_TS_WRITABLE)] {
        let g = make_fn(scope, &format!("get {name}"), 0, id, function_proto, false)?;
        def_accessor_pair(scope, ts_proto, name, Some(g), None)?;
    }
    let ts_ctor = make_fn(scope, "TransformStream", 0, N_TS_CTOR, function_proto, true)?;
    def_gc(scope, ts_ctor, "prototype", ts_proto, false, false, false)?;
    def_gc(scope, ts_proto, "constructor", ts_ctor, true, false, true)?;
    def_gc(scope, global, "TransformStream", ts_ctor, true, false, true)?;
    def_gc(scope, cache, KEY_TS_PROTO, ts_proto, false, false, false)?;

    // 5. TransformStreamDefaultController (WHATWG Streams §6.3)
    let ts_ctrl_proto = proto_with_tag(
        scope,
        object_proto,
        string_proto,
        "TransformStreamDefaultController",
    )?;
    let ds_get = make_fn(
        scope,
        "get desiredSize",
        0,
        N_TS_CTRL_DESIRED_SIZE,
        function_proto,
        false,
    )?;
    def_accessor_pair(scope, ts_ctrl_proto, "desiredSize", Some(ds_get), None)?;
    for (name, len, id) in [
        ("enqueue", 0, N_TS_CTRL_ENQUEUE),
        ("error", 0, N_TS_CTRL_ERROR),
        ("terminate", 0, N_TS_CTRL_TERMINATE),
    ] {
        let f = make_fn(scope, name, len, id, function_proto, false)?;
        def_gc(scope, ts_ctrl_proto, name, f, true, true, true)?;
    }
    let ts_ctrl_ctor = make_fn(
        scope,
        "TransformStreamDefaultController",
        0,
        N_TS_CTRL_CTOR,
        function_proto,
        true,
    )?;
    def_gc(
        scope,
        ts_ctrl_ctor,
        "prototype",
        ts_ctrl_proto,
        false,
        false,
        false,
    )?;
    def_gc(
        scope,
        ts_ctrl_proto,
        "constructor",
        ts_ctrl_ctor,
        true,
        false,
        true,
    )?;
    def_gc(
        scope,
        global,
        "TransformStreamDefaultController",
        ts_ctrl_ctor,
        true,
        false,
        true,
    )?;
    def_gc(
        scope,
        cache,
        KEY_TS_CTRL_PROTO,
        ts_ctrl_proto,
        false,
        false,
        false,
    )?;

    // 6. CountQueuingStrategy (WHATWG Streams §7.2)
    let cqs_proto = proto_with_tag(scope, object_proto, string_proto, "CountQueuingStrategy")?;
    let cqs_hwm = make_fn(
        scope,
        "get highWaterMark",
        0,
        N_COUNT_QS_HWM,
        function_proto,
        false,
    )?;
    def_accessor_pair(scope, cqs_proto, "highWaterMark", Some(cqs_hwm), None)?;
    let cqs_size = make_fn(scope, "size", 0, N_COUNT_QS_SIZE, function_proto, false)?;
    def_gc(scope, cqs_proto, "size", cqs_size, true, true, true)?;
    let cqs_ctor = make_fn(
        scope,
        "CountQueuingStrategy",
        1,
        N_COUNT_QS_CTOR,
        function_proto,
        true,
    )?;
    def_gc(scope, cqs_ctor, "prototype", cqs_proto, false, false, false)?;
    def_gc(scope, cqs_proto, "constructor", cqs_ctor, true, false, true)?;
    def_gc(
        scope,
        global,
        "CountQueuingStrategy",
        cqs_ctor,
        true,
        false,
        true,
    )?;
    def_gc(
        scope,
        cache,
        KEY_COUNT_QS_PROTO,
        cqs_proto,
        false,
        false,
        false,
    )?;

    // 7. ByteLengthQueuingStrategy (WHATWG Streams §7.1)
    let bqs_proto = proto_with_tag(
        scope,
        object_proto,
        string_proto,
        "ByteLengthQueuingStrategy",
    )?;
    let bqs_hwm = make_fn(
        scope,
        "get highWaterMark",
        0,
        N_BYTE_QS_HWM,
        function_proto,
        false,
    )?;
    def_accessor_pair(scope, bqs_proto, "highWaterMark", Some(bqs_hwm), None)?;
    let bqs_size = make_fn(scope, "size", 1, N_BYTE_QS_SIZE, function_proto, false)?;
    def_gc(scope, bqs_proto, "size", bqs_size, true, true, true)?;
    let bqs_ctor = make_fn(
        scope,
        "ByteLengthQueuingStrategy",
        1,
        N_BYTE_QS_CTOR,
        function_proto,
        true,
    )?;
    def_gc(scope, bqs_ctor, "prototype", bqs_proto, false, false, false)?;
    def_gc(scope, bqs_proto, "constructor", bqs_ctor, true, false, true)?;
    def_gc(
        scope,
        global,
        "ByteLengthQueuingStrategy",
        bqs_ctor,
        true,
        false,
        true,
    )?;
    def_gc(
        scope,
        cache,
        KEY_BYTE_QS_PROTO,
        bqs_proto,
        false,
        false,
        false,
    )?;

    Ok(())
}

/// Dispatches `WritableStream`, `TransformStream`, and queuing-strategy natives.
pub(crate) fn call<'gc>(
    vm: &mut Interp<'gc>,
    id: u32,
    callee: Val<'gc>,
    this: Val<'gc>,
    args: &[Val<'gc>],
    new_target: Val<'gc>,
    construct: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    let arg0 = args.first().copied().unwrap_or_else(Val::undef);
    let arg1 = args.get(1).copied().unwrap_or_else(Val::undef);
    let arg2 = args.get(2).copied().unwrap_or_else(Val::undef);
    match id {
        N_WS_CTOR => vm.ws_ctor(arg0, arg1, new_target, construct),
        N_WS_LOCKED => vm.ws_locked(this),
        N_WS_ABORT => vm.ws_abort(this, arg0),
        N_WS_CLOSE => vm.ws_close(this),
        N_WS_GET_WRITER => vm.ws_get_writer(this),

        N_WS_WRITER_CTOR => vm.ws_writer_ctor(arg0, new_target, construct),
        N_WS_WRITER_CLOSED => vm.ws_writer_closed(this),
        N_WS_WRITER_DESIRED_SIZE => vm.ws_writer_desired_size(this),
        N_WS_WRITER_READY => vm.ws_writer_ready(this),
        N_WS_WRITER_ABORT => vm.ws_writer_abort(this, arg0),
        N_WS_WRITER_CLOSE => vm.ws_writer_close(this),
        N_WS_WRITER_RELEASE_LOCK => vm.ws_writer_release_lock(this),
        N_WS_WRITER_WRITE => vm.ws_writer_write(this, arg0),

        N_WS_CTRL_CTOR => Err(vm.type_error("Illegal constructor")),
        N_WS_CTRL_SIGNAL => vm.ws_ctrl_signal(this),
        N_WS_CTRL_ERROR => vm.ws_ctrl_error(this, arg0),

        N_TS_CTOR => vm.ts_ctor(arg0, arg1, arg2, new_target, construct),
        N_TS_READABLE => vm.ts_readable(this),
        N_TS_WRITABLE => vm.ts_writable(this),

        N_TS_CTRL_CTOR => Err(vm.type_error("Illegal constructor")),
        N_TS_CTRL_DESIRED_SIZE => vm.ts_ctrl_desired_size(this),
        N_TS_CTRL_ENQUEUE => vm.ts_ctrl_enqueue(this, arg0),
        N_TS_CTRL_ERROR => vm.ts_ctrl_error(this, arg0),
        N_TS_CTRL_TERMINATE => vm.ts_ctrl_terminate(this),

        N_TS_SOURCE_START => vm.ts_source_start(callee, arg0),
        N_TS_SOURCE_CANCEL => vm.ts_source_cancel(callee, arg0),
        N_TS_SINK_WRITE => vm.ts_sink_write(callee, arg0),
        N_TS_SINK_CLOSE => vm.ts_sink_close(callee),
        N_TS_SINK_ABORT => vm.ts_sink_abort(callee, arg0),
        N_TS_FLUSH_FULFILLED => vm.ts_flush_fulfilled(callee),
        N_TS_FLUSH_REJECTED => vm.ts_flush_rejected(callee, arg0),

        N_WS_WRITE_FULFILLED => vm.ws_write_settled(callee, true, arg0),
        N_WS_WRITE_REJECTED => vm.ws_write_settled(callee, false, arg0),
        N_WS_CLOSE_FULFILLED => vm.ws_close_settled(callee, true, arg0),
        N_WS_CLOSE_REJECTED => vm.ws_close_settled(callee, false, arg0),
        N_WS_ABORT_FULFILLED => vm.ws_abort_settled(callee, true, arg0),
        N_WS_ABORT_REJECTED => vm.ws_abort_settled(callee, false, arg0),
        N_WS_START_REJECTED => vm.ws_start_rejected(callee, arg0),

        N_COUNT_QS_CTOR => vm.qs_ctor(arg0, new_target, construct, true),
        N_COUNT_QS_HWM => vm.qs_hwm(this, BRAND_COUNT_QS, "CountQueuingStrategy"),
        N_COUNT_QS_SIZE => Ok(Val::number(1.0)),
        N_BYTE_QS_CTOR => vm.qs_ctor(arg0, new_target, construct, false),
        N_BYTE_QS_HWM => vm.qs_hwm(this, BRAND_BYTE_QS, "ByteLengthQueuingStrategy"),
        N_BYTE_QS_SIZE => vm.get_str(arg0, "byteLength"),
        _ => Err(host(format!("unknown streams_writable native {id}"))),
    }
}

impl<'gc> Interp<'gc> {
    fn check_brand(
        &mut self,
        val: Val<'gc>,
        brand: u32,
        iface: &str,
    ) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let Some(cell) = val.cell else {
            return Err(self.type_error(&format!("Illegal invocation on {iface}")));
        };
        if self.scope.get(cell).map_err(fail_gc)?.primitive_id() != brand {
            return Err(self.type_error(&format!("Illegal invocation on {iface}")));
        }
        Ok(cell)
    }

    fn ws_is_branded(&self, val: Val<'gc>, brand: u32) -> Result<bool, Fail<'gc>> {
        let Some(cell) = val.cell else {
            return Ok(false);
        };
        Ok(self.scope.get(cell).map_err(fail_gc)?.primitive_id() == brand)
    }

    fn ws_resolved_undef(&mut self) -> Result<Val<'gc>, Fail<'gc>> {
        self.with_native_roots(|vm| {
            let p = vm.new_async_promise()?;
            let p_root = vm.root_native(Val::from_cell(p));
            if let Some(cell) = p_root.get(vm).cell {
                vm.async_resolve_result(cell, Val::undef())?;
            }
            Ok(p_root.get(vm))
        })
    }

    fn ws_rejected_with(&mut self, reason: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.with_native_roots(|vm| {
            let r_root = vm.root_native(reason);
            let p = vm.new_async_promise()?;
            let p_root = vm.root_native(Val::from_cell(p));
            if let Some(cell) = p_root.get(vm).cell {
                vm.async_reject_result(cell, r_root.get(vm))?;
            }
            Ok(p_root.get(vm))
        })
    }

    fn ws_optional_method(&mut self, obj: Val<'gc>, name: &str) -> Result<Val<'gc>, Fail<'gc>> {
        if self.is_undefined(obj) {
            return Ok(Val::undef());
        }
        let val = self.get_str(obj, name)?;
        if self.is_undefined(val) {
            return Ok(Val::undef());
        }
        if !self.is_callable(val)? {
            return Err(self.type_error(&format!("{name} must be a function")));
        }
        Ok(val)
    }

    fn ws_extract_hwm(&mut self, strategy: Val<'gc>, default_hwm: f64) -> Result<f64, Fail<'gc>> {
        if self.is_undefined(strategy) {
            return Ok(default_hwm);
        }
        if !self.is_object(strategy)? {
            return Err(self.type_error("QueuingStrategy must be an object"));
        }
        let raw = self.get_str(strategy, "highWaterMark")?;
        if self.is_undefined(raw) {
            return Ok(default_hwm);
        }
        let hwm = self.to_number(raw)?;
        if hwm.is_nan() || hwm < 0.0 {
            return Err(self.range_error("highWaterMark must be a non-negative number"));
        }
        Ok(hwm)
    }

    // --- CountQueuingStrategy & ByteLengthQueuingStrategy (WHATWG Streams §7) ---

    fn qs_ctor(
        &mut self,
        init: Val<'gc>,
        new_target: Val<'gc>,
        construct: bool,
        is_count: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let name = if is_count {
            "CountQueuingStrategy"
        } else {
            "ByteLengthQueuingStrategy"
        };
        if !construct {
            return Err(self.type_error(&format!("Constructor {name} requires 'new'")));
        }
        self.with_native_roots(|vm| {
            let init_root = vm.root_native(init);
            let nt_root = vm.root_native(new_target);
            if !vm.is_object(init_root.get(vm))? {
                return Err(vm.type_error(&format!("{name} init must be an object")));
            }
            let hwm_raw = vm.get_str(init_root.get(vm), "highWaterMark")?;
            if vm.is_undefined(hwm_raw) {
                return Err(vm.type_error("highWaterMark is required"));
            }
            let hwm = vm.to_number(hwm_raw)?;
            let proto = vm.sb_proto(if is_count {
                KEY_COUNT_QS_PROTO
            } else {
                KEY_BYTE_QS_PROTO
            })?;
            let brand = if is_count {
                BRAND_COUNT_QS
            } else {
                BRAND_BYTE_QS
            };
            let cell = vm.alloc_with(|token| {
                let mut obj = JsCell::blank(KIND_ORDINARY);
                obj.set_proto(token.field(proto));
                obj.set_primitive_id(brand);
                obj.set_number(hwm);
                obj
            })?;
            let inst_root = vm.root_native(Val::from_cell(cell));
            apply_new_target(vm, inst_root.get(vm), nt_root.get(vm))
        })
    }

    fn qs_hwm(&mut self, this: Val<'gc>, brand: u32, iface: &str) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.check_brand(this, brand, iface)?;
        let hwm = self.scope.get(cell).map_err(fail_gc)?.number();
        Ok(Val::number(hwm))
    }

    // --- WritableStream (WHATWG Streams §5.2) ---

    fn ws_ctor(
        &mut self,
        sink: Val<'gc>,
        strategy: Val<'gc>,
        new_target: Val<'gc>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !construct {
            return Err(self.type_error("Constructor WritableStream requires 'new'"));
        }
        self.with_native_roots(|vm| {
            let sink_root = vm.root_native(sink);
            let strat_root = vm.root_native(strategy);
            let nt_root = vm.root_native(new_target);

            if !vm.is_undefined(sink_root.get(vm)) {
                if !vm.is_object(sink_root.get(vm))? {
                    return Err(vm.type_error("WritableStream underlyingSink must be an object"));
                }
                let ty = vm.get_str(sink_root.get(vm), "type")?;
                if !vm.is_undefined(ty) {
                    return Err(vm.range_error("Invalid WritableStream type"));
                }
            }
            let start_fn = vm.ws_optional_method(sink_root.get(vm), "start")?;
            let start_root = vm.root_native(start_fn);
            let write_fn = vm.ws_optional_method(sink_root.get(vm), "write")?;
            let write_root = vm.root_native(write_fn);
            let close_fn = vm.ws_optional_method(sink_root.get(vm), "close")?;
            let close_root = vm.root_native(close_fn);
            let abort_fn = vm.ws_optional_method(sink_root.get(vm), "abort")?;
            let abort_root = vm.root_native(abort_fn);
            let hwm = vm.ws_extract_hwm(strat_root.get(vm), 1.0)?;

            // Allocate WritableStream instance.
            let ws_proto = vm.sb_proto(KEY_WS_PROTO)?;
            let ws_cell = vm.alloc_with(|token| {
                let mut obj = JsCell::blank(KIND_ORDINARY);
                obj.set_proto(token.field(ws_proto));
                obj.set_primitive_id(BRAND_WRITABLE_STREAM);
                obj.set_number(hwm);
                obj
            })?;
            let ws_root = vm.root_native(Val::from_cell(ws_cell));
            let inst = apply_new_target(vm, ws_root.get(vm), nt_root.get(vm))?;
            let ws_root = vm.root_native(inst);

            // Allocate AbortController / AbortSignal for controller.signal if available.
            let win = Val::from_cell(vm.global);
            let ac_ctor = vm.get_str(win, "AbortController")?;
            let (ac_val, sig_val) = if vm.is_callable(ac_ctor)? {
                let ac = vm.invoke(ac_ctor, Val::undef(), Vec::new(), ac_ctor, true)?;
                let ac_r = vm.root_native(ac);
                let sig = vm.get_str(ac_r.get(vm), "signal")?;
                (ac_r.get(vm), sig)
            } else {
                let sig = vm.new_object()?;
                let sig_r = vm.root_native(sig);
                vm.set_str(sig_r.get(vm), "aborted", Val::bool(false), true)?;
                (Val::undef(), sig_r.get(vm))
            };
            let ac_root = vm.root_native(ac_val);
            let sig_root = vm.root_native(sig_val);

            // Allocate WritableStreamDefaultController.
            let ctrl_proto = vm.sb_proto(KEY_WS_CTRL_PROTO)?;
            let ctrl_cell = vm.alloc_with(|token| {
                let mut obj = JsCell::blank(KIND_ORDINARY);
                obj.set_proto(token.field(ctrl_proto));
                obj.set_primitive_id(BRAND_WS_CTRL);
                obj
            })?;
            let ctrl_root = vm.root_native(Val::from_cell(ctrl_cell));
            vm.set_str(ctrl_root.get(vm), "\0stream", ws_root.get(vm), true)?;
            vm.set_str(ctrl_root.get(vm), "\0signal", sig_root.get(vm), true)?;
            vm.set_str(
                ctrl_root.get(vm),
                "\0abortController",
                ac_root.get(vm),
                true,
            )?;

            // Populate internal WritableStream slots.
            let writable_str = vm.new_string("writable")?;
            vm.set_str(ws_root.get(vm), "\0state", writable_str, true)?;
            vm.set_str(ws_root.get(vm), "\0sink", sink_root.get(vm), true)?;
            vm.set_str(ws_root.get(vm), "\0writeFn", write_root.get(vm), true)?;
            vm.set_str(ws_root.get(vm), "\0closeFn", close_root.get(vm), true)?;
            vm.set_str(ws_root.get(vm), "\0abortFn", abort_root.get(vm), true)?;
            vm.set_str(ws_root.get(vm), "\0controller", ctrl_root.get(vm), true)?;
            vm.set_str(ws_root.get(vm), "\0writer", Val::undef(), true)?;
            vm.set_str(ws_root.get(vm), "\0storedError", Val::undef(), true)?;
            vm.set_str(ws_root.get(vm), "\0queueSize", Val::number(0.0), true)?;
            vm.set_str(ws_root.get(vm), "\0hwm", Val::number(hwm), true)?;

            // Invoke underlyingSink.start(controller) synchronously (Streams §5.6.3).
            if !vm.is_undefined(start_root.get(vm)) {
                let res = vm.call_value(
                    start_root.get(vm),
                    sink_root.get(vm),
                    &[ctrl_root.get(vm)],
                    CallMode::Call,
                )?;
                let res_root = vm.root_native(res);
                if vm.is_object(res_root.get(vm))?
                    && let Some(ws_c) = ws_root.get(vm).cell
                {
                    let on_rej = vm.sb_callback_fn(N_WS_START_REJECTED, ws_c)?;
                    vm.sb_promise_then(res_root.get(vm), Val::undef(), on_rej)?;
                }
            }
            Ok(ws_root.get(vm))
        })
    }

    fn ws_locked(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let _ = self.check_brand(this, BRAND_WRITABLE_STREAM, "WritableStream")?;
        let writer = self.get_str(this, "\0writer")?;
        Ok(Val::bool(!self.is_undefined(writer)))
    }

    fn ws_get_writer(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let _ = self.check_brand(this, BRAND_WRITABLE_STREAM, "WritableStream")?;
        self.ws_acquire_writer(this, Val::undef())
    }

    fn ws_abort(&mut self, this: Val<'gc>, reason: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        if !self.ws_is_branded(this, BRAND_WRITABLE_STREAM)? {
            return self.sb_reject_type_error("Illegal invocation on WritableStream");
        }
        self.with_native_roots(|vm| {
            let ws_root = vm.root_native(this);
            let reason_root = vm.root_native(reason);
            let writer = vm.get_str(ws_root.get(vm), "\0writer")?;
            if !vm.is_undefined(writer) {
                return vm.sb_reject_type_error("Cannot abort a locked WritableStream");
            }
            vm.ws_abort_internal(ws_root.get(vm), reason_root.get(vm))
        })
    }

    fn ws_close(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        if !self.ws_is_branded(this, BRAND_WRITABLE_STREAM)? {
            return self.sb_reject_type_error("Illegal invocation on WritableStream");
        }
        self.with_native_roots(|vm| {
            let ws_root = vm.root_native(this);
            let writer = vm.get_str(ws_root.get(vm), "\0writer")?;
            if !vm.is_undefined(writer) {
                return vm.sb_reject_type_error("Cannot close a locked WritableStream");
            }
            vm.ws_close_internal(ws_root.get(vm))
        })
    }

    // --- WritableStreamDefaultWriter (WHATWG Streams §5.4) ---

    fn ws_writer_ctor(
        &mut self,
        stream: Val<'gc>,
        new_target: Val<'gc>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !construct {
            return Err(self.type_error("Constructor WritableStreamDefaultWriter requires 'new'"));
        }
        self.ws_acquire_writer(stream, new_target)
    }

    fn ws_acquire_writer(
        &mut self,
        stream: Val<'gc>,
        new_target: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let _ = self.check_brand(stream, BRAND_WRITABLE_STREAM, "WritableStream")?;
        self.with_native_roots(|vm| {
            let ws_root = vm.root_native(stream);
            let nt_root = vm.root_native(new_target);
            let existing = vm.get_str(ws_root.get(vm), "\0writer")?;
            if !vm.is_undefined(existing) {
                return Err(vm.type_error("WritableStream is locked"));
            }
            let proto = vm.sb_proto(KEY_WS_WRITER_PROTO)?;
            let cell = vm.alloc_with(|token| {
                let mut obj = JsCell::blank(KIND_ORDINARY);
                obj.set_proto(token.field(proto));
                obj.set_primitive_id(BRAND_WS_WRITER);
                obj
            })?;
            let writer_root = vm.root_native(Val::from_cell(cell));
            let inst = if vm.is_undefined(nt_root.get(vm)) {
                writer_root.get(vm)
            } else {
                apply_new_target(vm, writer_root.get(vm), nt_root.get(vm))?
            };
            let writer_root = vm.root_native(inst);

            let state_val = vm.get_str(ws_root.get(vm), "\0state")?;
            let state = vm.to_string(state_val)?;

            let closed_p = vm.new_async_promise()?;
            let closed_root = vm.root_native(Val::from_cell(closed_p));
            let ready_p = vm.new_async_promise()?;
            let ready_root = vm.root_native(Val::from_cell(ready_p));

            match state.as_str() {
                "closed" => {
                    if let Some(c) = closed_root.get(vm).cell {
                        vm.async_resolve_result(c, Val::undef())?;
                    }
                    if let Some(r) = ready_root.get(vm).cell {
                        vm.async_resolve_result(r, Val::undef())?;
                    }
                }
                "errored" => {
                    let err = vm.get_str(ws_root.get(vm), "\0storedError")?;
                    let err_root = vm.root_native(err);
                    if let Some(c) = closed_root.get(vm).cell {
                        vm.async_reject_result(c, err_root.get(vm))?;
                    }
                    if let Some(r) = ready_root.get(vm).cell {
                        vm.async_reject_result(r, err_root.get(vm))?;
                    }
                }
                _ => {
                    if let Some(r) = ready_root.get(vm).cell {
                        vm.async_resolve_result(r, Val::undef())?;
                    }
                }
            }

            vm.set_str(writer_root.get(vm), "\0stream", ws_root.get(vm), true)?;
            vm.set_str(writer_root.get(vm), "\0closed", closed_root.get(vm), true)?;
            vm.set_str(writer_root.get(vm), "\0ready", ready_root.get(vm), true)?;
            vm.set_str(ws_root.get(vm), "\0writer", writer_root.get(vm), true)?;
            Ok(writer_root.get(vm))
        })
    }

    fn ws_writer_closed(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        if !self.ws_is_branded(this, BRAND_WS_WRITER)? {
            return self.sb_reject_type_error("Illegal invocation on WritableStreamDefaultWriter");
        }
        self.get_str(this, "\0closed")
    }

    fn ws_writer_ready(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        if !self.ws_is_branded(this, BRAND_WS_WRITER)? {
            return self.sb_reject_type_error("Illegal invocation on WritableStreamDefaultWriter");
        }
        self.get_str(this, "\0ready")
    }

    fn ws_writer_desired_size(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let _ = self.check_brand(this, BRAND_WS_WRITER, "WritableStreamDefaultWriter")?;
        self.with_native_roots(|vm| {
            let writer_root = vm.root_native(this);
            let stream = vm.get_str(writer_root.get(vm), "\0stream")?;
            if vm.is_undefined(stream) {
                return Err(vm.type_error("WritableStreamDefaultWriter is released"));
            }
            let ws_root = vm.root_native(stream);
            let state_val = vm.get_str(ws_root.get(vm), "\0state")?;
            let state = vm.to_string(state_val)?;
            match state.as_str() {
                "errored" => Ok(Val::null()),
                "closed" | "closing" => Ok(Val::number(0.0)),
                _ => {
                    let hwm_v = vm.get_str(ws_root.get(vm), "\0hwm")?;
                    let hwm = vm.to_number(hwm_v)?;
                    let qs_v = vm.get_str(ws_root.get(vm), "\0queueSize")?;
                    let qs = vm.to_number(qs_v)?;
                    Ok(Val::number(hwm - qs))
                }
            }
        })
    }

    fn ws_writer_write(&mut self, this: Val<'gc>, chunk: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        if !self.ws_is_branded(this, BRAND_WS_WRITER)? {
            return self.sb_reject_type_error("Illegal invocation on WritableStreamDefaultWriter");
        }
        self.with_native_roots(|vm| {
            let writer_root = vm.root_native(this);
            let chunk_root = vm.root_native(chunk);
            let stream = vm.get_str(writer_root.get(vm), "\0stream")?;
            if vm.is_undefined(stream) {
                return vm.sb_reject_type_error("Cannot write to a released writer");
            }
            let ws_root = vm.root_native(stream);
            let state_val = vm.get_str(ws_root.get(vm), "\0state")?;
            let state = vm.to_string(state_val)?;
            match state.as_str() {
                "errored" => {
                    let err = vm.get_str(ws_root.get(vm), "\0storedError")?;
                    return vm.ws_rejected_with(err);
                }
                "closed" | "closing" => {
                    return vm.sb_reject_type_error("Cannot write to a closed WritableStream");
                }
                _ => {}
            }
            let write_fn = vm.get_str(ws_root.get(vm), "\0writeFn")?;
            if vm.is_undefined(write_fn) {
                return vm.ws_resolved_undef();
            }
            let write_fn_root = vm.root_native(write_fn);
            let sink = vm.get_str(ws_root.get(vm), "\0sink")?;
            let sink_root = vm.root_native(sink);
            let ctrl = vm.get_str(ws_root.get(vm), "\0controller")?;
            let ctrl_root = vm.root_native(ctrl);
            let out_p = vm.new_async_promise()?;
            let out_root = vm.root_native(Val::from_cell(out_p));
            let res = match vm.call_value(
                write_fn_root.get(vm),
                sink_root.get(vm),
                &[chunk_root.get(vm), ctrl_root.get(vm)],
                CallMode::Call,
            ) {
                Ok(v) => v,
                Err(Fail::Throw(err)) => {
                    let err_root = vm.root_native(err);
                    vm.ws_error_internal(ws_root.get(vm), err_root.get(vm))?;
                    if let Some(cell) = out_root.get(vm).cell {
                        vm.async_reject_result(cell, err_root.get(vm))?;
                    }
                    return Ok(out_root.get(vm));
                }
                Err(other) => return Err(other),
            };
            let res_root = vm.root_native(res);
            let box_obj = vm.new_object()?;
            let box_root = vm.root_native(box_obj);
            vm.set_str(box_root.get(vm), "stream", ws_root.get(vm), true)?;
            vm.set_str(box_root.get(vm), "promise", out_root.get(vm), true)?;
            if let Some(box_cell) = box_root.get(vm).cell {
                let on_ful = vm.sb_callback_fn(N_WS_WRITE_FULFILLED, box_cell)?;
                let on_ful_root = vm.root_native(on_ful);
                if let Some(box_cell) = box_root.get(vm).cell {
                    let on_rej = vm.sb_callback_fn(N_WS_WRITE_REJECTED, box_cell)?;
                    let on_rej_root = vm.root_native(on_rej);
                    vm.sb_promise_then(res_root.get(vm), on_ful_root.get(vm), on_rej_root.get(vm))?;
                }
            }
            Ok(out_root.get(vm))
        })
    }

    fn ws_write_settled(
        &mut self,
        callee: Val<'gc>,
        fulfilled: bool,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.with_native_roots(|vm| {
            let val_root = vm.root_native(value);
            let target = vm.sb_callback_target(callee)?;
            let target_root = vm.root_native(target);
            let stream = vm.get_str(target_root.get(vm), "stream")?;
            let ws_root = vm.root_native(stream);
            let out_p = vm.get_str(target_root.get(vm), "promise")?;
            let out_root = vm.root_native(out_p);
            if fulfilled {
                if let Some(cell) = out_root.get(vm).cell {
                    vm.async_resolve_result(cell, Val::undef())?;
                }
            } else {
                vm.ws_error_internal(ws_root.get(vm), val_root.get(vm))?;
                if let Some(cell) = out_root.get(vm).cell {
                    vm.async_reject_result(cell, val_root.get(vm))?;
                }
            }
            Ok(Val::undef())
        })
    }

    fn ws_writer_close(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        if !self.ws_is_branded(this, BRAND_WS_WRITER)? {
            return self.sb_reject_type_error("Illegal invocation on WritableStreamDefaultWriter");
        }
        self.with_native_roots(|vm| {
            let writer_root = vm.root_native(this);
            let stream = vm.get_str(writer_root.get(vm), "\0stream")?;
            if vm.is_undefined(stream) {
                return vm.sb_reject_type_error("Cannot close a released writer");
            }
            vm.ws_close_internal(stream)
        })
    }

    fn ws_writer_abort(&mut self, this: Val<'gc>, reason: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        if !self.ws_is_branded(this, BRAND_WS_WRITER)? {
            return self.sb_reject_type_error("Illegal invocation on WritableStreamDefaultWriter");
        }
        self.with_native_roots(|vm| {
            let writer_root = vm.root_native(this);
            let reason_root = vm.root_native(reason);
            let stream = vm.get_str(writer_root.get(vm), "\0stream")?;
            if vm.is_undefined(stream) {
                return vm.sb_reject_type_error("Cannot abort a released writer");
            }
            vm.ws_abort_internal(stream, reason_root.get(vm))
        })
    }

    fn ws_writer_release_lock(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let _ = self.check_brand(this, BRAND_WS_WRITER, "WritableStreamDefaultWriter")?;
        self.with_native_roots(|vm| {
            let writer_root = vm.root_native(this);
            let stream = vm.get_str(writer_root.get(vm), "\0stream")?;
            if vm.is_undefined(stream) {
                return Ok(Val::undef());
            }
            let ws_root = vm.root_native(stream);
            vm.set_str(ws_root.get(vm), "\0writer", Val::undef(), true)?;
            vm.set_str(writer_root.get(vm), "\0stream", Val::undef(), true)?;
            let err = vm.sb_make_type_error_val("WritableStreamDefaultWriter lock released")?;
            let err_root = vm.root_native(err);
            let closed_p = vm.ws_rejected_with(err_root.get(vm))?;
            let closed_root = vm.root_native(closed_p);
            let ready_p = vm.ws_rejected_with(err_root.get(vm))?;
            let ready_root = vm.root_native(ready_p);
            vm.set_str(writer_root.get(vm), "\0closed", closed_root.get(vm), true)?;
            vm.set_str(writer_root.get(vm), "\0ready", ready_root.get(vm), true)?;
            Ok(Val::undef())
        })
    }

    // --- WritableStreamDefaultController (WHATWG Streams §5.5) ---

    fn ws_ctrl_signal(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let _ = self.check_brand(this, BRAND_WS_CTRL, "WritableStreamDefaultController")?;
        self.get_str(this, "\0signal")
    }

    fn ws_ctrl_error(&mut self, this: Val<'gc>, reason: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let _ = self.check_brand(this, BRAND_WS_CTRL, "WritableStreamDefaultController")?;
        self.with_native_roots(|vm| {
            let ctrl_root = vm.root_native(this);
            let reason_root = vm.root_native(reason);
            let stream = vm.get_str(ctrl_root.get(vm), "\0stream")?;
            if !vm.is_undefined(stream) {
                vm.ws_error_internal(stream, reason_root.get(vm))?;
            }
            Ok(Val::undef())
        })
    }

    fn ws_start_rejected(
        &mut self,
        callee: Val<'gc>,
        reason: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.with_native_roots(|vm| {
            let reason_root = vm.root_native(reason);
            let stream = vm.sb_callback_target(callee)?;
            vm.ws_error_internal(stream, reason_root.get(vm))?;
            Ok(Val::undef())
        })
    }

    // --- WritableStream internal transitions ---

    fn ws_close_internal(&mut self, stream: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.with_native_roots(|vm| {
            let ws_root = vm.root_native(stream);
            let state_val = vm.get_str(ws_root.get(vm), "\0state")?;
            let state = vm.to_string(state_val)?;
            match state.as_str() {
                "closed" | "closing" => {
                    return vm.sb_reject_type_error("WritableStream is already closed or closing");
                }
                "errored" => {
                    let err = vm.get_str(ws_root.get(vm), "\0storedError")?;
                    return vm.ws_rejected_with(err);
                }
                _ => {}
            }
            let closing_str = vm.new_string("closing")?;
            vm.set_str(ws_root.get(vm), "\0state", closing_str, true)?;

            let close_fn = vm.get_str(ws_root.get(vm), "\0closeFn")?;
            if vm.is_undefined(close_fn) {
                vm.ws_finish_close(ws_root.get(vm))?;
                return vm.ws_resolved_undef();
            }
            let close_fn_root = vm.root_native(close_fn);
            let sink = vm.get_str(ws_root.get(vm), "\0sink")?;
            let sink_root = vm.root_native(sink);
            let out_p = vm.new_async_promise()?;
            let out_root = vm.root_native(Val::from_cell(out_p));
            let res = match vm.call_value(
                close_fn_root.get(vm),
                sink_root.get(vm),
                &[],
                CallMode::Call,
            ) {
                Ok(v) => v,
                Err(Fail::Throw(err)) => {
                    let err_root = vm.root_native(err);
                    vm.ws_error_internal(ws_root.get(vm), err_root.get(vm))?;
                    if let Some(cell) = out_root.get(vm).cell {
                        vm.async_reject_result(cell, err_root.get(vm))?;
                    }
                    return Ok(out_root.get(vm));
                }
                Err(other) => return Err(other),
            };
            let res_root = vm.root_native(res);
            let box_obj = vm.new_object()?;
            let box_root = vm.root_native(box_obj);
            vm.set_str(box_root.get(vm), "stream", ws_root.get(vm), true)?;
            vm.set_str(box_root.get(vm), "promise", out_root.get(vm), true)?;
            if let Some(box_cell) = box_root.get(vm).cell {
                let on_ful = vm.sb_callback_fn(N_WS_CLOSE_FULFILLED, box_cell)?;
                let on_ful_root = vm.root_native(on_ful);
                if let Some(box_cell) = box_root.get(vm).cell {
                    let on_rej = vm.sb_callback_fn(N_WS_CLOSE_REJECTED, box_cell)?;
                    let on_rej_root = vm.root_native(on_rej);
                    vm.sb_promise_then(res_root.get(vm), on_ful_root.get(vm), on_rej_root.get(vm))?;
                }
            }
            Ok(out_root.get(vm))
        })
    }

    fn ws_close_settled(
        &mut self,
        callee: Val<'gc>,
        fulfilled: bool,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.with_native_roots(|vm| {
            let val_root = vm.root_native(value);
            let target = vm.sb_callback_target(callee)?;
            let target_root = vm.root_native(target);
            let stream = vm.get_str(target_root.get(vm), "stream")?;
            let ws_root = vm.root_native(stream);
            let out_p = vm.get_str(target_root.get(vm), "promise")?;
            let out_root = vm.root_native(out_p);
            if fulfilled {
                vm.ws_finish_close(ws_root.get(vm))?;
                if let Some(cell) = out_root.get(vm).cell {
                    vm.async_resolve_result(cell, Val::undef())?;
                }
            } else {
                vm.ws_error_internal(ws_root.get(vm), val_root.get(vm))?;
                if let Some(cell) = out_root.get(vm).cell {
                    vm.async_reject_result(cell, val_root.get(vm))?;
                }
            }
            Ok(Val::undef())
        })
    }

    fn ws_finish_close(&mut self, stream: Val<'gc>) -> Result<(), Fail<'gc>> {
        self.with_native_roots(|vm| {
            let ws_root = vm.root_native(stream);
            let closed_str = vm.new_string("closed")?;
            vm.set_str(ws_root.get(vm), "\0state", closed_str, true)?;
            let writer = vm.get_str(ws_root.get(vm), "\0writer")?;
            if !vm.is_undefined(writer) {
                let writer_root = vm.root_native(writer);
                let closed_p = vm.get_str(writer_root.get(vm), "\0closed")?;
                if let Some(cell) = closed_p.cell {
                    vm.async_resolve_result(cell, Val::undef())?;
                }
            }
            Ok(())
        })
    }

    fn ws_abort_internal(
        &mut self,
        stream: Val<'gc>,
        reason: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.with_native_roots(|vm| {
            let ws_root = vm.root_native(stream);
            let reason_root = vm.root_native(reason);
            let state_val = vm.get_str(ws_root.get(vm), "\0state")?;
            let state = vm.to_string(state_val)?;
            if state == "closed" || state == "errored" {
                return vm.ws_resolved_undef();
            }
            // Signal abort on controller's AbortController if present.
            let ctrl = vm.get_str(ws_root.get(vm), "\0controller")?;
            if !vm.is_undefined(ctrl) {
                let ctrl_root = vm.root_native(ctrl);
                let ac = vm.get_str(ctrl_root.get(vm), "\0abortController")?;
                if !vm.is_undefined(ac) {
                    let ac_root = vm.root_native(ac);
                    let abort_m = vm.get_str(ac_root.get(vm), "abort")?;
                    if vm.is_callable(abort_m)? {
                        let _ = vm.call_value(
                            abort_m,
                            ac_root.get(vm),
                            &[reason_root.get(vm)],
                            CallMode::Call,
                        );
                    }
                }
            }
            vm.ws_error_internal(ws_root.get(vm), reason_root.get(vm))?;
            let abort_fn = vm.get_str(ws_root.get(vm), "\0abortFn")?;
            if vm.is_undefined(abort_fn) {
                return vm.ws_resolved_undef();
            }
            let abort_fn_root = vm.root_native(abort_fn);
            let sink = vm.get_str(ws_root.get(vm), "\0sink")?;
            let sink_root = vm.root_native(sink);
            let out_p = vm.new_async_promise()?;
            let out_root = vm.root_native(Val::from_cell(out_p));
            let res = match vm.call_value(
                abort_fn_root.get(vm),
                sink_root.get(vm),
                &[reason_root.get(vm)],
                CallMode::Call,
            ) {
                Ok(v) => v,
                Err(Fail::Throw(err)) => {
                    let err_root = vm.root_native(err);
                    if let Some(cell) = out_root.get(vm).cell {
                        vm.async_reject_result(cell, err_root.get(vm))?;
                    }
                    return Ok(out_root.get(vm));
                }
                Err(other) => return Err(other),
            };
            let res_root = vm.root_native(res);
            let box_obj = vm.new_object()?;
            let box_root = vm.root_native(box_obj);
            vm.set_str(box_root.get(vm), "promise", out_root.get(vm), true)?;
            if let Some(box_cell) = box_root.get(vm).cell {
                let on_ful = vm.sb_callback_fn(N_WS_ABORT_FULFILLED, box_cell)?;
                let on_ful_root = vm.root_native(on_ful);
                if let Some(box_cell) = box_root.get(vm).cell {
                    let on_rej = vm.sb_callback_fn(N_WS_ABORT_REJECTED, box_cell)?;
                    let on_rej_root = vm.root_native(on_rej);
                    vm.sb_promise_then(res_root.get(vm), on_ful_root.get(vm), on_rej_root.get(vm))?;
                }
            }
            Ok(out_root.get(vm))
        })
    }

    fn ws_abort_settled(
        &mut self,
        callee: Val<'gc>,
        fulfilled: bool,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.with_native_roots(|vm| {
            let val_root = vm.root_native(value);
            let target = vm.sb_callback_target(callee)?;
            let out_p = vm.get_str(target, "promise")?;
            if let Some(cell) = out_p.cell {
                if fulfilled {
                    vm.async_resolve_result(cell, Val::undef())?;
                } else {
                    vm.async_reject_result(cell, val_root.get(vm))?;
                }
            }
            Ok(Val::undef())
        })
    }

    fn ws_error_internal(&mut self, stream: Val<'gc>, error: Val<'gc>) -> Result<(), Fail<'gc>> {
        self.with_native_roots(|vm| {
            let ws_root = vm.root_native(stream);
            let err_root = vm.root_native(error);
            let state_val = vm.get_str(ws_root.get(vm), "\0state")?;
            let state = vm.to_string(state_val)?;
            if state == "closed" || state == "errored" {
                return Ok(());
            }
            let errored_str = vm.new_string("errored")?;
            vm.set_str(ws_root.get(vm), "\0state", errored_str, true)?;
            vm.set_str(ws_root.get(vm), "\0storedError", err_root.get(vm), true)?;
            let writer = vm.get_str(ws_root.get(vm), "\0writer")?;
            if !vm.is_undefined(writer) {
                let writer_root = vm.root_native(writer);
                let closed_p = vm.get_str(writer_root.get(vm), "\0closed")?;
                if let Some(cell) = closed_p.cell {
                    vm.async_reject_result(cell, err_root.get(vm))?;
                }
            }
            Ok(())
        })
    }

    // --- TransformStream (WHATWG Streams §6.2) ---

    fn ts_ctor(
        &mut self,
        transformer: Val<'gc>,
        writable_strategy: Val<'gc>,
        readable_strategy: Val<'gc>,
        new_target: Val<'gc>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !construct {
            return Err(self.type_error("Constructor TransformStream requires 'new'"));
        }
        self.with_native_roots(|vm| {
            let tf_root = vm.root_native(transformer);
            let ws_strat_root = vm.root_native(writable_strategy);
            let rs_strat_root = vm.root_native(readable_strategy);
            let nt_root = vm.root_native(new_target);

            if !vm.is_undefined(tf_root.get(vm)) {
                if !vm.is_object(tf_root.get(vm))? {
                    return Err(vm.type_error("TransformStream transformer must be an object"));
                }
                let rt = vm.get_str(tf_root.get(vm), "readableType")?;
                if !vm.is_undefined(rt) {
                    return Err(vm.range_error("Invalid TransformStream readableType"));
                }
                let wt = vm.get_str(tf_root.get(vm), "writableType")?;
                if !vm.is_undefined(wt) {
                    return Err(vm.range_error("Invalid TransformStream writableType"));
                }
            }
            let start_fn = vm.ws_optional_method(tf_root.get(vm), "start")?;
            let start_root = vm.root_native(start_fn);
            let transform_fn = vm.ws_optional_method(tf_root.get(vm), "transform")?;
            let transform_root = vm.root_native(transform_fn);
            let flush_fn = vm.ws_optional_method(tf_root.get(vm), "flush")?;
            let flush_root = vm.root_native(flush_fn);
            let cancel_fn = vm.ws_optional_method(tf_root.get(vm), "cancel")?;
            let cancel_root = vm.root_native(cancel_fn);

            // Shared state between readable source, writable sink, and TransformStreamDefaultController.
            let state = vm.new_object()?;
            let state_root = vm.root_native(state);
            vm.set_str(state_root.get(vm), "transformer", tf_root.get(vm), true)?;
            vm.set_str(
                state_root.get(vm),
                "transformFn",
                transform_root.get(vm),
                true,
            )?;
            vm.set_str(state_root.get(vm), "flushFn", flush_root.get(vm), true)?;
            vm.set_str(state_root.get(vm), "cancelFn", cancel_root.get(vm), true)?;
            vm.set_str(state_root.get(vm), "readableController", Val::undef(), true)?;
            vm.set_str(state_root.get(vm), "writableStream", Val::undef(), true)?;

            // Allocate TransformStreamDefaultController.
            let ts_ctrl_proto = vm.sb_proto(KEY_TS_CTRL_PROTO)?;
            let ts_ctrl_cell = vm.alloc_with(|token| {
                let mut obj = JsCell::blank(KIND_ORDINARY);
                obj.set_proto(token.field(ts_ctrl_proto));
                obj.set_primitive_id(BRAND_TS_CTRL);
                obj
            })?;
            let ts_ctrl_root = vm.root_native(Val::from_cell(ts_ctrl_cell));
            vm.set_str(ts_ctrl_root.get(vm), "\0state", state_root.get(vm), true)?;
            vm.set_str(
                state_root.get(vm),
                "tsController",
                ts_ctrl_root.get(vm),
                true,
            )?;

            // Create underlying source for readable side.
            let source = vm.new_object()?;
            let source_root = vm.root_native(source);
            if let Some(state_cell) = state_root.get(vm).cell {
                let rs_start = vm.sb_callback_fn(N_TS_SOURCE_START, state_cell)?;
                let rs_start_root = vm.root_native(rs_start);
                vm.set_str(source_root.get(vm), "start", rs_start_root.get(vm), true)?;
            }
            if let Some(state_cell) = state_root.get(vm).cell {
                let rs_cancel = vm.sb_callback_fn(N_TS_SOURCE_CANCEL, state_cell)?;
                let rs_cancel_root = vm.root_native(rs_cancel);
                vm.set_str(source_root.get(vm), "cancel", rs_cancel_root.get(vm), true)?;
            }
            let win = Val::from_cell(vm.global);
            let rs_ctor = vm.get_str(win, "ReadableStream")?;
            let rs_ctor_root = vm.root_native(rs_ctor);
            let readable = vm.invoke(
                rs_ctor_root.get(vm),
                Val::undef(),
                vec![source_root.get(vm), rs_strat_root.get(vm)],
                rs_ctor_root.get(vm),
                true,
            )?;
            let readable_root = vm.root_native(readable);

            // Create underlying sink for writable side.
            let sink = vm.new_object()?;
            let sink_root = vm.root_native(sink);
            if let Some(state_cell) = state_root.get(vm).cell {
                let ws_write = vm.sb_callback_fn(N_TS_SINK_WRITE, state_cell)?;
                let ws_write_root = vm.root_native(ws_write);
                vm.set_str(sink_root.get(vm), "write", ws_write_root.get(vm), true)?;
            }
            if let Some(state_cell) = state_root.get(vm).cell {
                let ws_close = vm.sb_callback_fn(N_TS_SINK_CLOSE, state_cell)?;
                let ws_close_root = vm.root_native(ws_close);
                vm.set_str(sink_root.get(vm), "close", ws_close_root.get(vm), true)?;
            }
            if let Some(state_cell) = state_root.get(vm).cell {
                let ws_abort = vm.sb_callback_fn(N_TS_SINK_ABORT, state_cell)?;
                let ws_abort_root = vm.root_native(ws_abort);
                vm.set_str(sink_root.get(vm), "abort", ws_abort_root.get(vm), true)?;
            }
            let win = Val::from_cell(vm.global);
            let ws_ctor = vm.get_str(win, "WritableStream")?;
            let ws_ctor_root = vm.root_native(ws_ctor);
            let writable = vm.invoke(
                ws_ctor_root.get(vm),
                Val::undef(),
                vec![sink_root.get(vm), ws_strat_root.get(vm)],
                ws_ctor_root.get(vm),
                true,
            )?;
            let writable_root = vm.root_native(writable);
            vm.set_str(
                state_root.get(vm),
                "writableStream",
                writable_root.get(vm),
                true,
            )?;

            // Allocate TransformStream instance.
            let ts_proto = vm.sb_proto(KEY_TS_PROTO)?;
            let ts_cell = vm.alloc_with(|token| {
                let mut obj = JsCell::blank(KIND_ORDINARY);
                obj.set_proto(token.field(ts_proto));
                obj.set_primitive_id(BRAND_TRANSFORM_STREAM);
                obj
            })?;
            let ts_root = vm.root_native(Val::from_cell(ts_cell));
            let inst = apply_new_target(vm, ts_root.get(vm), nt_root.get(vm))?;
            let ts_root = vm.root_native(inst);
            vm.set_str(ts_root.get(vm), "\0readable", readable_root.get(vm), true)?;
            vm.set_str(ts_root.get(vm), "\0writable", writable_root.get(vm), true)?;

            // Invoke transformer.start(tsController) synchronously (Streams §6.2.3).
            if !vm.is_undefined(start_root.get(vm)) {
                let _ = vm.call_value(
                    start_root.get(vm),
                    tf_root.get(vm),
                    &[ts_ctrl_root.get(vm)],
                    CallMode::Call,
                )?;
            }
            Ok(ts_root.get(vm))
        })
    }

    fn ts_readable(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let _ = self.check_brand(this, BRAND_TRANSFORM_STREAM, "TransformStream")?;
        self.get_str(this, "\0readable")
    }

    fn ts_writable(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let _ = self.check_brand(this, BRAND_TRANSFORM_STREAM, "TransformStream")?;
        self.get_str(this, "\0writable")
    }

    // --- TransformStreamDefaultController (WHATWG Streams §6.3) ---

    fn ts_ctrl_desired_size(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let _ = self.check_brand(this, BRAND_TS_CTRL, "TransformStreamDefaultController")?;
        self.with_native_roots(|vm| {
            let state = vm.get_str(this, "\0state")?;
            let r_ctrl = vm.get_str(state, "readableController")?;
            if vm.is_undefined(r_ctrl) {
                return Ok(Val::null());
            }
            vm.get_str(r_ctrl, "desiredSize")
        })
    }

    fn ts_ctrl_enqueue(&mut self, this: Val<'gc>, chunk: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let _ = self.check_brand(this, BRAND_TS_CTRL, "TransformStreamDefaultController")?;
        self.with_native_roots(|vm| {
            let chunk_root = vm.root_native(chunk);
            let state = vm.get_str(this, "\0state")?;
            let r_ctrl = vm.get_str(state, "readableController")?;
            if vm.is_undefined(r_ctrl) {
                return Err(vm.type_error("TransformStream readable controller unavailable"));
            }
            let r_ctrl_root = vm.root_native(r_ctrl);
            let enqueue = vm.get_str(r_ctrl_root.get(vm), "enqueue")?;
            let _ = vm.call_value(
                enqueue,
                r_ctrl_root.get(vm),
                &[chunk_root.get(vm)],
                CallMode::Call,
            )?;
            Ok(Val::undef())
        })
    }

    fn ts_ctrl_error(&mut self, this: Val<'gc>, reason: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let _ = self.check_brand(this, BRAND_TS_CTRL, "TransformStreamDefaultController")?;
        self.with_native_roots(|vm| {
            let reason_root = vm.root_native(reason);
            let state = vm.get_str(this, "\0state")?;
            let state_root = vm.root_native(state);
            vm.ts_error_both(state_root.get(vm), reason_root.get(vm))?;
            Ok(Val::undef())
        })
    }

    fn ts_ctrl_terminate(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let _ = self.check_brand(this, BRAND_TS_CTRL, "TransformStreamDefaultController")?;
        self.with_native_roots(|vm| {
            let state = vm.get_str(this, "\0state")?;
            let state_root = vm.root_native(state);
            let r_ctrl = vm.get_str(state_root.get(vm), "readableController")?;
            if !vm.is_undefined(r_ctrl) {
                let r_ctrl_root = vm.root_native(r_ctrl);
                let close = vm.get_str(r_ctrl_root.get(vm), "close")?;
                let _ = vm.call_value(close, r_ctrl_root.get(vm), &[], CallMode::Call);
            }
            let ws = vm.get_str(state_root.get(vm), "writableStream")?;
            if !vm.is_undefined(ws) {
                let ws_root = vm.root_native(ws);
                let err = vm.sb_make_type_error_val("TransformStream has been terminated")?;
                vm.ws_error_internal(ws_root.get(vm), err)?;
            }
            Ok(Val::undef())
        })
    }

    // --- TransformStream internal sink/source callbacks ---

    fn ts_source_start(
        &mut self,
        callee: Val<'gc>,
        controller: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.with_native_roots(|vm| {
            let ctrl_root = vm.root_native(controller);
            let state = vm.sb_callback_target(callee)?;
            vm.set_str(state, "readableController", ctrl_root.get(vm), true)?;
            Ok(Val::undef())
        })
    }

    fn ts_source_cancel(
        &mut self,
        callee: Val<'gc>,
        reason: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.with_native_roots(|vm| {
            let reason_root = vm.root_native(reason);
            let state = vm.sb_callback_target(callee)?;
            let state_root = vm.root_native(state);
            let cancel_fn = vm.get_str(state_root.get(vm), "cancelFn")?;
            if !vm.is_undefined(cancel_fn) {
                let cancel_root = vm.root_native(cancel_fn);
                let tf = vm.get_str(state_root.get(vm), "transformer")?;
                let tf_root = vm.root_native(tf);
                let _ = vm.call_value(
                    cancel_root.get(vm),
                    tf_root.get(vm),
                    &[reason_root.get(vm)],
                    CallMode::Call,
                )?;
            }
            let ws = vm.get_str(state_root.get(vm), "writableStream")?;
            if !vm.is_undefined(ws) {
                vm.ws_error_internal(ws, reason_root.get(vm))?;
            }
            Ok(Val::undef())
        })
    }

    fn ts_sink_write(&mut self, callee: Val<'gc>, chunk: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.with_native_roots(|vm| {
            let chunk_root = vm.root_native(chunk);
            let state = vm.sb_callback_target(callee)?;
            let state_root = vm.root_native(state);
            let transform_fn = vm.get_str(state_root.get(vm), "transformFn")?;
            let ts_ctrl = vm.get_str(state_root.get(vm), "tsController")?;
            let ts_ctrl_root = vm.root_native(ts_ctrl);
            if vm.is_undefined(transform_fn) {
                // Identity transform: forward chunk directly to readable side.
                let _ = vm.ts_ctrl_enqueue(ts_ctrl_root.get(vm), chunk_root.get(vm))?;
                return Ok(Val::undef());
            }
            let tf_fn_root = vm.root_native(transform_fn);
            let tf = vm.get_str(state_root.get(vm), "transformer")?;
            let tf_root = vm.root_native(tf);
            vm.call_value(
                tf_fn_root.get(vm),
                tf_root.get(vm),
                &[chunk_root.get(vm), ts_ctrl_root.get(vm)],
                CallMode::Call,
            )
        })
    }

    fn ts_sink_close(&mut self, callee: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.with_native_roots(|vm| {
            let state = vm.sb_callback_target(callee)?;
            let state_root = vm.root_native(state);
            let flush_fn = vm.get_str(state_root.get(vm), "flushFn")?;
            if vm.is_undefined(flush_fn) {
                vm.ts_close_readable(state_root.get(vm))?;
                return Ok(Val::undef());
            }
            let flush_root = vm.root_native(flush_fn);
            let tf = vm.get_str(state_root.get(vm), "transformer")?;
            let tf_root = vm.root_native(tf);
            let ts_ctrl = vm.get_str(state_root.get(vm), "tsController")?;
            let ts_ctrl_root = vm.root_native(ts_ctrl);
            let out_p = vm.new_async_promise()?;
            let out_root = vm.root_native(Val::from_cell(out_p));
            let res = match vm.call_value(
                flush_root.get(vm),
                tf_root.get(vm),
                &[ts_ctrl_root.get(vm)],
                CallMode::Call,
            ) {
                Ok(v) => v,
                Err(Fail::Throw(err)) => {
                    let err_root = vm.root_native(err);
                    vm.ts_error_both(state_root.get(vm), err_root.get(vm))?;
                    if let Some(cell) = out_root.get(vm).cell {
                        vm.async_reject_result(cell, err_root.get(vm))?;
                    }
                    return Ok(out_root.get(vm));
                }
                Err(other) => return Err(other),
            };
            let res_root = vm.root_native(res);
            let box_obj = vm.new_object()?;
            let box_root = vm.root_native(box_obj);
            vm.set_str(box_root.get(vm), "state", state_root.get(vm), true)?;
            vm.set_str(box_root.get(vm), "promise", out_root.get(vm), true)?;
            if let Some(box_cell) = box_root.get(vm).cell {
                let on_ful = vm.sb_callback_fn(N_TS_FLUSH_FULFILLED, box_cell)?;
                let on_ful_root = vm.root_native(on_ful);
                if let Some(box_cell) = box_root.get(vm).cell {
                    let on_rej = vm.sb_callback_fn(N_TS_FLUSH_REJECTED, box_cell)?;
                    let on_rej_root = vm.root_native(on_rej);
                    vm.sb_promise_then(res_root.get(vm), on_ful_root.get(vm), on_rej_root.get(vm))?;
                }
            }
            Ok(out_root.get(vm))
        })
    }

    fn ts_flush_fulfilled(&mut self, callee: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.with_native_roots(|vm| {
            let target = vm.sb_callback_target(callee)?;
            let target_root = vm.root_native(target);
            let state = vm.get_str(target_root.get(vm), "state")?;
            let state_root = vm.root_native(state);
            let out_p = vm.get_str(target_root.get(vm), "promise")?;
            let out_root = vm.root_native(out_p);
            vm.ts_close_readable(state_root.get(vm))?;
            if let Some(cell) = out_root.get(vm).cell {
                vm.async_resolve_result(cell, Val::undef())?;
            }
            Ok(Val::undef())
        })
    }

    fn ts_flush_rejected(
        &mut self,
        callee: Val<'gc>,
        reason: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.with_native_roots(|vm| {
            let reason_root = vm.root_native(reason);
            let target = vm.sb_callback_target(callee)?;
            let target_root = vm.root_native(target);
            let state = vm.get_str(target_root.get(vm), "state")?;
            let state_root = vm.root_native(state);
            let out_p = vm.get_str(target_root.get(vm), "promise")?;
            let out_root = vm.root_native(out_p);
            vm.ts_error_both(state_root.get(vm), reason_root.get(vm))?;
            if let Some(cell) = out_root.get(vm).cell {
                vm.async_reject_result(cell, reason_root.get(vm))?;
            }
            Ok(Val::undef())
        })
    }

    fn ts_sink_abort(&mut self, callee: Val<'gc>, reason: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.with_native_roots(|vm| {
            let reason_root = vm.root_native(reason);
            let state = vm.sb_callback_target(callee)?;
            let state_root = vm.root_native(state);
            let cancel_fn = vm.get_str(state_root.get(vm), "cancelFn")?;
            if !vm.is_undefined(cancel_fn) {
                let cancel_root = vm.root_native(cancel_fn);
                let tf = vm.get_str(state_root.get(vm), "transformer")?;
                let tf_root = vm.root_native(tf);
                let _ = vm.call_value(
                    cancel_root.get(vm),
                    tf_root.get(vm),
                    &[reason_root.get(vm)],
                    CallMode::Call,
                )?;
            }
            vm.ts_error_both(state_root.get(vm), reason_root.get(vm))?;
            Ok(Val::undef())
        })
    }

    fn ts_close_readable(&mut self, state: Val<'gc>) -> Result<(), Fail<'gc>> {
        self.with_native_roots(|vm| {
            let r_ctrl = vm.get_str(state, "readableController")?;
            if !vm.is_undefined(r_ctrl) {
                let r_ctrl_root = vm.root_native(r_ctrl);
                let close = vm.get_str(r_ctrl_root.get(vm), "close")?;
                let _ = vm.call_value(close, r_ctrl_root.get(vm), &[], CallMode::Call);
            }
            Ok(())
        })
    }

    fn ts_error_both(&mut self, state: Val<'gc>, reason: Val<'gc>) -> Result<(), Fail<'gc>> {
        self.with_native_roots(|vm| {
            let state_root = vm.root_native(state);
            let reason_root = vm.root_native(reason);
            let r_ctrl = vm.get_str(state_root.get(vm), "readableController")?;
            if !vm.is_undefined(r_ctrl) {
                let r_ctrl_root = vm.root_native(r_ctrl);
                let err_m = vm.get_str(r_ctrl_root.get(vm), "error")?;
                let _ = vm.call_value(
                    err_m,
                    r_ctrl_root.get(vm),
                    &[reason_root.get(vm)],
                    CallMode::Call,
                );
            }
            let ws = vm.get_str(state_root.get(vm), "writableStream")?;
            if !vm.is_undefined(ws) {
                vm.ws_error_internal(ws, reason_root.get(vm))?;
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::dom_traversal_test_host::TraversalDom;
    use crate::{Realm, VmError, test_config};

    fn dom_realm() -> Result<Realm, VmError> {
        let mut realm = Realm::with_config(test_config())?;
        realm.install_dom(Box::new(TraversalDom::new()))?;
        Ok(realm)
    }

    #[test]
    fn writable_stream_writes_closes_and_aborts() -> Result<(), VmError> {
        let mut realm = dom_realm()?;
        let outcome = realm.eval(
            r"
            (async () => {
                const log = [];
                const ws = new WritableStream({
                    start(ctrl) {
                        log.push('start:' + typeof ctrl.signal.aborted);
                    },
                    async write(chunk) {
                        await Promise.resolve();
                        log.push('w:' + chunk);
                    },
                    close() {
                        log.push('close');
                    }
                });
                const lockedBefore = ws.locked;
                const writer = ws.getWriter();
                const lockedDuring = ws.locked;
                await writer.ready;
                await writer.write('a');
                await writer.write('b');
                await writer.close();
                await writer.closed;
                writer.releaseLock();
                globalThis.__wsRes = [lockedBefore, lockedDuring, ws.locked, ...log].join(',');
            })();
            ",
        )?;
        let _ = outcome;
        let check = realm.eval("globalThis.__wsRes")?;
        assert_eq!(check.value, "false,true,false,start:boolean,w:a,w:b,close");
        Ok(())
    }

    #[test]
    fn transform_stream_pipe_through_and_pipe_to_round_trip() -> Result<(), VmError> {
        let mut realm = dom_realm()?;
        let _ = realm.eval(
            r"
            (async () => {
                const src = new ReadableStream({
                    start(c) {
                        c.enqueue('hello');
                        c.enqueue('world');
                        c.close();
                    }
                });
                const upper = new TransformStream({
                    async transform(chunk, controller) {
                        await Promise.resolve();
                        controller.enqueue(chunk.toUpperCase());
                    },
                    flush(controller) {
                        controller.enqueue('!');
                    }
                });
                const identity = new TransformStream();
                const out = [];
                const dest = new WritableStream({
                    write(chunk) { out.push(chunk); }
                });
                await src.pipeThrough(upper).pipeThrough(identity).pipeTo(dest);
                globalThis.__tsRes = [
                    Object.prototype.toString.call(upper),
                    Object.prototype.toString.call(dest),
                    out.join('-')
                ].join('|');
            })();
            ",
        )?;
        let check = realm.eval("globalThis.__tsRes")?;
        assert_eq!(
            check.value,
            "[object TransformStream]|[object WritableStream]|HELLO-WORLD-!"
        );
        Ok(())
    }

    #[test]
    fn queuing_strategies_and_transform_terminate_work() -> Result<(), VmError> {
        let mut realm = dom_realm()?;
        let res = realm.eval(
            r"
            const cqs = new CountQueuingStrategy({ highWaterMark: 4 });
            const bqs = new ByteLengthQueuingStrategy({ highWaterMark: 1024 });
            const ts = new TransformStream(
                { start(c) { c.enqueue(new Uint8Array(3)); c.terminate(); } },
                cqs,
                bqs
            );
            [
                cqs.highWaterMark,
                cqs.size('x'),
                bqs.highWaterMark,
                bqs.size(new Uint8Array(12)),
                ts.readable instanceof ReadableStream,
                ts.writable instanceof WritableStream
            ].join(',')
            ",
        )?;
        assert_eq!(res.value, "4,1,1024,12,true,true");
        Ok(())
    }
}
