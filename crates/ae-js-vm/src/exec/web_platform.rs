//! Web platform globals and geometry/streaming/font/observer interfaces.
//!
//! Spec:
//! - CSSOM View §4 & §4.2 (`window.devicePixelRatio`, `window.screen`, `Screen`, `ScreenOrientation`)
//! - WHATWG HTML §3.1.1 (`HTMLDocument`), §7.3.1 (`window.frames`/`parent`/`top`/`length`),
//!   §9.4.3 (`window.postMessage`)
//! - CSS Font Loading 3 §2.1 (`FontFace`)
//! - Geometry Interfaces 1 §3 (`DOMMatrixReadOnly`, `DOMMatrix`)
//! - W3C Performance Timeline §3 (`PerformanceObserver`)
//! - WHATWG Encoding §8.5–§8.6 (`TextEncoderStream`, `TextDecoderStream`)

use ae_gc::{Gc, GcError, GcScope};
use ae_url::Url as ParsedUrl;

use super::dom_event::{FLAG_INITIALIZED, FLAG_TRUSTED};
use super::exec_run::fail_gc;
use super::window_event::WINDOW_TARGET_KEY;
use super::{CallMode, Fail, Interp, PKey, Val, host};
use crate::cell::{
    JsCell, KIND_DOM_EVENT, KIND_DOM_EVENT_TARGET, KIND_FUNCTION, KIND_ORDINARY, KIND_STRING, Key,
};
use crate::native::{
    DOM_MESSAGE_EVENT_PROTO_ROOT, SYM_TO_STRING_TAG, apply_new_target, def_accessor_pair, def_gc,
    def_gc_key, make_fn,
};

// Native IDs reserved in the unused 31_120..=31_200 block (after html_globals 31_100..=31_104).
const N_WP_BASE: u32 = 31_120;
const N_SCREEN_GET: u32 = 31_120;
const N_SCREEN_WIDTH: u32 = 31_121;
const N_SCREEN_HEIGHT: u32 = 31_122;
const N_SCREEN_COLOR_DEPTH: u32 = 31_123;
const N_SCREEN_ZERO: u32 = 31_124;
const N_SCREEN_ORIENTATION: u32 = 31_125;
const N_SCREEN_ORIENTATION_TYPE: u32 = 31_126;
const N_DEVICE_PIXEL_RATIO: u32 = 31_127;
const N_WINDOW_SELF_ALIAS: u32 = 31_128;
const N_WINDOW_LENGTH: u32 = 31_129;
const N_WINDOW_POST_MESSAGE: u32 = 31_130;
const N_WINDOW_POST_MESSAGE_DELIVER: u32 = 31_131;

const N_FONT_FACE_CTOR: u32 = 31_132;
const N_FONT_FACE_LOAD: u32 = 31_133;
const N_FONT_SET_ADD: u32 = 31_134;
const N_FONT_SET_DELETE: u32 = 31_135;
const N_FONT_SET_CLEAR: u32 = 31_136;

const N_PERF_OBS_CTOR: u32 = 31_137;
const N_PERF_OBS_OBSERVE: u32 = 31_138;
const N_PERF_OBS_DISCONNECT: u32 = 31_139;
const N_PERF_OBS_TAKE_RECORDS: u32 = 31_140;
const N_PERF_OBS_SUPPORTED: u32 = 31_141;

const N_DOM_MATRIX_RO_CTOR: u32 = 31_142;
const N_DOM_MATRIX_CTOR: u32 = 31_143;
const N_DOM_MATRIX_FROM_MATRIX: u32 = 31_144;
const N_DOM_MATRIX_FROM_F32: u32 = 31_145;
const N_DOM_MATRIX_FROM_F64: u32 = 31_146;
const N_DOM_MATRIX_IS2D: u32 = 31_147;
const N_DOM_MATRIX_IS_IDENTITY: u32 = 31_148;
const N_DOM_MATRIX_TRANSLATE: u32 = 31_149;
const N_DOM_MATRIX_SCALE: u32 = 31_150;
const N_DOM_MATRIX_SCALE3D: u32 = 31_151;
const N_DOM_MATRIX_ROTATE: u32 = 31_152;
const N_DOM_MATRIX_ROTATE_VEC: u32 = 31_153;
const N_DOM_MATRIX_ROTATE_AXIS: u32 = 31_154;
const N_DOM_MATRIX_SKEW_X: u32 = 31_155;
const N_DOM_MATRIX_SKEW_Y: u32 = 31_156;
const N_DOM_MATRIX_MULTIPLY: u32 = 31_157;
const N_DOM_MATRIX_FLIP_X: u32 = 31_158;
const N_DOM_MATRIX_FLIP_Y: u32 = 31_159;
const N_DOM_MATRIX_INVERSE: u32 = 31_160;
const N_DOM_MATRIX_TRANSFORM_POINT: u32 = 31_161;
const N_DOM_MATRIX_TO_F32: u32 = 31_162;
const N_DOM_MATRIX_TO_F64: u32 = 31_163;
const N_DOM_MATRIX_TO_JSON: u32 = 31_164;
const N_DOM_MATRIX_TO_STRING: u32 = 31_165;
const N_DOM_MATRIX_SET_VALUE: u32 = 31_166;
const N_DOM_MATRIX_PRE_MULTIPLY_SELF: u32 = 31_167;
// Mutable Self variants reuse immutable ops with in-place writeback.
const N_DOM_MATRIX_TRANSLATE_SELF: u32 = 31_168;
const N_DOM_MATRIX_SCALE_SELF: u32 = 31_169;
const N_DOM_MATRIX_SCALE3D_SELF: u32 = 31_170;
const N_DOM_MATRIX_ROTATE_SELF: u32 = 31_171;
const N_DOM_MATRIX_ROTATE_VEC_SELF: u32 = 31_172;
const N_DOM_MATRIX_ROTATE_AXIS_SELF: u32 = 31_173;
const N_DOM_MATRIX_SKEW_X_SELF: u32 = 31_174;
const N_DOM_MATRIX_SKEW_Y_SELF: u32 = 31_175;
const N_DOM_MATRIX_MULTIPLY_SELF: u32 = 31_176;
const N_DOM_MATRIX_INVERT_SELF: u32 = 31_177;

const N_TEXT_ENC_STREAM_CTOR: u32 = 31_178;
const N_TEXT_DEC_STREAM_CTOR: u32 = 31_179;
const N_TEXT_STREAM_START: u32 = 31_180;
const N_TEXT_STREAM_GET_WRITER: u32 = 31_181;
const N_TEXT_STREAM_WRITER_WRITE: u32 = 31_182;
const N_TEXT_STREAM_WRITER_CLOSE: u32 = 31_183;
const N_TEXT_STREAM_WRITER_ABORT: u32 = 31_184;
const N_TEXT_STREAM_WRITER_RELEASE: u32 = 31_185;
const N_ILLEGAL_CTOR: u32 = 31_186;
const N_REPLACE_SCREEN: u32 = 31_187;
const N_REPLACE_DPR: u32 = 31_188;
const N_REPLACE_FRAMES: u32 = 31_189;
const N_REPLACE_PARENT: u32 = 31_190;
const N_REPLACE_LENGTH: u32 = 31_191;
// 16 getters + 16 setters for m11..m44 (and 2D aliases a..f map to the same indices).
const N_DM_COMP_GET_BASE: u32 = 31_200; // 31_200..=31_215
const N_DM_COMP_SET_BASE: u32 = 31_216; // 31_216..=31_231
const N_WP_END: u32 = 31_232;

const KEY_SCREEN_SINGLETON: &str = "wp.screen";
pub(crate) const KEY_SCREEN_ORIENTATION: &str = "wp.screenOrientation";
const KEY_POST_MSG_DELIVER: &str = "wp.postMessageDeliver";
const KEY_FONT_FACE_PROTO: &str = "wp.fontFace.proto";
const KEY_PERF_OBS_PROTO: &str = "wp.perfObs.proto";
const KEY_DM_RO_PROTO: &str = "wp.domMatrixRO.proto";
const KEY_DM_PROTO: &str = "wp.domMatrix.proto";
const KEY_TES_PROTO: &str = "wp.textEncoderStream.proto";
const KEY_TDS_PROTO: &str = "wp.textDecoderStream.proto";
const KEY_TS_START: &str = "wp.ts.start";
const KEY_TS_GET_WRITER: &str = "wp.ts.getWriter";
const KEY_TS_WRITE: &str = "wp.ts.write";
const KEY_TS_CLOSE: &str = "wp.ts.close";
const KEY_TS_ABORT: &str = "wp.ts.abort";
const KEY_TS_RELEASE: &str = "wp.ts.release";

const BRAND_DOM_MATRIX: u32 = 0x444D_5458;
const BRAND_DOM_MATRIX_MUT: u32 = 0x444D_544D;
const BRAND_FONT_FACE: u32 = 0x464E_5446;
const BRAND_PERF_OBS: u32 = 0x504F_4253;

const SLOT_DM_ELEMS: &str = "\0dm";
const SLOT_DM_IS2D: &str = "\0dm2d";

/// Returns `true` when `id` belongs to this Web platform module.
pub(crate) fn owns(id: u32) -> bool {
    (N_WP_BASE..N_WP_END).contains(&id)
}

/// Dispatches Web platform global natives.
pub(crate) fn call<'gc>(
    vm: &mut Interp<'gc>,
    id: u32,
    this: Val<'gc>,
    args: &[Val<'gc>],
    new_target: Val<'gc>,
    construct: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    let arg = |i: usize| args.get(i).copied().unwrap_or_else(Val::undef);
    if (N_DM_COMP_GET_BASE..N_DM_COMP_SET_BASE).contains(&id) {
        return dm_get_component(
            vm,
            this,
            usize::try_from(id - N_DM_COMP_GET_BASE).unwrap_or(0),
        );
    }
    if (N_DM_COMP_SET_BASE..N_WP_END).contains(&id) {
        return dm_set_component(
            vm,
            this,
            usize::try_from(id - N_DM_COMP_SET_BASE).unwrap_or(0),
            arg(0),
        );
    }
    match id {
        N_ILLEGAL_CTOR => Err(vm.type_error("Illegal constructor")),
        N_SCREEN_GET => {
            let cache = vm.dom_cache_value()?;
            vm.get_str(cache, KEY_SCREEN_SINGLETON)
        }
        N_SCREEN_WIDTH => vm.window_viewport_dimension(true),
        N_SCREEN_HEIGHT => vm.window_viewport_dimension(false),
        N_SCREEN_COLOR_DEPTH => Ok(Val::number(24.0)),
        N_SCREEN_ZERO => Ok(Val::number(0.0)),
        N_SCREEN_ORIENTATION => {
            let cache = vm.dom_cache_value()?;
            vm.get_str(cache, KEY_SCREEN_ORIENTATION)
        }
        N_SCREEN_ORIENTATION_TYPE => {
            let w = vm.window_viewport_dimension(true)?;
            let h = vm.window_viewport_dimension(false)?;
            let wn = vm.to_number(w)?;
            let hn = vm.to_number(h)?;
            vm.new_string(if wn >= hn {
                "landscape-primary"
            } else {
                "portrait-primary"
            })
        }
        N_DEVICE_PIXEL_RATIO => Ok(Val::number(1.0)),
        N_WINDOW_SELF_ALIAS => {
            crate::exec::window_extra::window_this(vm, this, false)?;
            vm.window_object()
        }
        N_WINDOW_LENGTH => {
            crate::exec::window_extra::window_this(vm, this, false)?;
            Ok(Val::number(vm.window_frame_count()?))
        }
        N_REPLACE_SCREEN => replaceable_set(vm, this, "screen", arg(0)),
        N_REPLACE_DPR => replaceable_set(vm, this, "devicePixelRatio", arg(0)),
        N_REPLACE_FRAMES => replaceable_set(vm, this, "frames", arg(0)),
        N_REPLACE_PARENT => replaceable_set(vm, this, "parent", arg(0)),
        N_REPLACE_LENGTH => replaceable_set(vm, this, "length", arg(0)),
        N_WINDOW_POST_MESSAGE => {
            crate::exec::window_extra::window_this(vm, this, true)?;
            window_post_message(vm, args)
        }
        N_WINDOW_POST_MESSAGE_DELIVER => window_post_message_deliver(vm, arg(0), arg(1)),

        N_FONT_FACE_CTOR => font_face_ctor(vm, args, new_target, construct),
        N_FONT_FACE_LOAD => font_face_load(vm, this),
        N_FONT_SET_ADD => vm.font_set_add(this, arg(0)),
        N_FONT_SET_DELETE => vm.font_set_delete(this, arg(0)),
        N_FONT_SET_CLEAR => vm.font_set_clear(this),

        N_PERF_OBS_CTOR => perf_obs_ctor(vm, args, new_target, construct),
        N_PERF_OBS_OBSERVE => perf_obs_observe(vm, this, arg(0)),
        N_PERF_OBS_DISCONNECT => {
            require_brand(vm, this, BRAND_PERF_OBS)?;
            Ok(Val::undef())
        }
        N_PERF_OBS_TAKE_RECORDS => {
            require_brand(vm, this, BRAND_PERF_OBS)?;
            vm.new_array()
        }
        N_PERF_OBS_SUPPORTED => perf_obs_supported_types(vm),

        N_DOM_MATRIX_RO_CTOR => dm_ctor(vm, args, new_target, construct, false),
        N_DOM_MATRIX_CTOR => dm_ctor(vm, args, new_target, construct, true),
        N_DOM_MATRIX_FROM_MATRIX => dm_from_matrix(vm, this, arg(0)),
        N_DOM_MATRIX_FROM_F32 | N_DOM_MATRIX_FROM_F64 => dm_from_float_array(vm, this, arg(0)),
        N_DOM_MATRIX_IS2D => {
            let (_, is2d) = dm_read(vm, this)?;
            Ok(Val::bool(is2d))
        }
        N_DOM_MATRIX_IS_IDENTITY => {
            let (m, _) = dm_read(vm, this)?;
            Ok(Val::bool(mat_is_identity(&m)))
        }
        N_DOM_MATRIX_TRANSLATE => dm_translate(vm, this, args, false),
        N_DOM_MATRIX_TRANSLATE_SELF => dm_translate(vm, this, args, true),
        N_DOM_MATRIX_SCALE => dm_scale(vm, this, args, false),
        N_DOM_MATRIX_SCALE_SELF => dm_scale(vm, this, args, true),
        N_DOM_MATRIX_SCALE3D => dm_scale3d(vm, this, args, false),
        N_DOM_MATRIX_SCALE3D_SELF => dm_scale3d(vm, this, args, true),
        N_DOM_MATRIX_ROTATE => dm_rotate(vm, this, args, false),
        N_DOM_MATRIX_ROTATE_SELF => dm_rotate(vm, this, args, true),
        N_DOM_MATRIX_ROTATE_VEC => dm_rotate_vec(vm, this, args, false),
        N_DOM_MATRIX_ROTATE_VEC_SELF => dm_rotate_vec(vm, this, args, true),
        N_DOM_MATRIX_ROTATE_AXIS => dm_rotate_axis(vm, this, args, false),
        N_DOM_MATRIX_ROTATE_AXIS_SELF => dm_rotate_axis(vm, this, args, true),
        N_DOM_MATRIX_SKEW_X => dm_skew(vm, this, arg(0), true, false),
        N_DOM_MATRIX_SKEW_X_SELF => dm_skew(vm, this, arg(0), true, true),
        N_DOM_MATRIX_SKEW_Y => dm_skew(vm, this, arg(0), false, false),
        N_DOM_MATRIX_SKEW_Y_SELF => dm_skew(vm, this, arg(0), false, true),
        N_DOM_MATRIX_MULTIPLY => dm_multiply(vm, this, arg(0), false, false),
        N_DOM_MATRIX_MULTIPLY_SELF => dm_multiply(vm, this, arg(0), true, false),
        N_DOM_MATRIX_PRE_MULTIPLY_SELF => dm_multiply(vm, this, arg(0), true, true),
        N_DOM_MATRIX_FLIP_X => dm_flip(vm, this, true),
        N_DOM_MATRIX_FLIP_Y => dm_flip(vm, this, false),
        N_DOM_MATRIX_INVERSE => dm_inverse(vm, this, false),
        N_DOM_MATRIX_INVERT_SELF => dm_inverse(vm, this, true),
        N_DOM_MATRIX_TRANSFORM_POINT => dm_transform_point(vm, this, arg(0)),
        N_DOM_MATRIX_TO_F32 => dm_to_typed_array(vm, this, "Float32Array"),
        N_DOM_MATRIX_TO_F64 => dm_to_typed_array(vm, this, "Float64Array"),
        N_DOM_MATRIX_TO_JSON => dm_to_json(vm, this),
        N_DOM_MATRIX_TO_STRING => dm_to_string(vm, this),
        N_DOM_MATRIX_SET_VALUE => dm_set_value(vm, this, arg(0)),

        N_TEXT_ENC_STREAM_CTOR => text_stream_ctor(vm, args, new_target, construct, true),
        N_TEXT_DEC_STREAM_CTOR => text_stream_ctor(vm, args, new_target, construct, false),
        N_TEXT_STREAM_START => text_stream_start(vm, this, arg(0)),
        N_TEXT_STREAM_GET_WRITER => text_stream_get_writer(vm, this),
        N_TEXT_STREAM_WRITER_WRITE => text_stream_writer_write(vm, this, arg(0)),
        N_TEXT_STREAM_WRITER_CLOSE => text_stream_writer_close(vm, this),
        N_TEXT_STREAM_WRITER_ABORT => text_stream_writer_abort(vm, this, arg(0)),
        N_TEXT_STREAM_WRITER_RELEASE => text_stream_writer_release(vm, this),
        _ => Err(host("unknown web_platform native id")),
    }
}

/// Installs Web platform globals and constructors onto the DOM realm.
#[allow(clippy::too_many_arguments)]
pub(crate) fn install<'gc>(
    scope: &mut GcScope<'gc>,
    global: Gc<'gc, JsCell>,
    cache: Gc<'gc, JsCell>,
    object_proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
    event_target_proto: Gc<'gc, JsCell>,
    document_ctor: Gc<'gc, JsCell>,
    font_set_proto: Gc<'gc, JsCell>,
) -> Result<(), GcError> {
    // 1. HTMLDocument legacy window alias (WHATWG HTML §3.1.1).
    def_gc(
        scope,
        global,
        "HTMLDocument",
        document_ctor,
        true,
        false,
        true,
    )?;

    // 2. Screen & ScreenOrientation (CSSOM View §4.2).
    install_screen(
        scope,
        global,
        cache,
        object_proto,
        string_proto,
        function_proto,
        event_target_proto,
    )?;

    // 3. Window view/browsing-context globals (CSSOM View §4, WHATWG HTML §7.3.1, §9.4.3).
    // Web IDL §3.3.13: `devicePixelRatio`, `frames`, `parent`, `length`, and
    // `screen` are `[Replaceable]` on `Window`; `top` is `[LegacyUnforgeable]`.
    for (name, get_id, set_id) in [
        (
            "devicePixelRatio",
            N_DEVICE_PIXEL_RATIO,
            Some(N_REPLACE_DPR),
        ),
        ("frames", N_WINDOW_SELF_ALIAS, Some(N_REPLACE_FRAMES)),
        ("parent", N_WINDOW_SELF_ALIAS, Some(N_REPLACE_PARENT)),
        ("top", N_WINDOW_SELF_ALIAS, None),
        ("length", N_WINDOW_LENGTH, Some(N_REPLACE_LENGTH)),
    ] {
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
        def_accessor_pair(scope, global, name, Some(getter), setter)?;
    }
    let pm_fn = make_fn(
        scope,
        "postMessage",
        // Spec: WHATWG HTML §7.3.3 + Web IDL §3.7.4: `targetOrigin`/`options`
        // is optional, so the interface method `.length` is 1.
        1,
        N_WINDOW_POST_MESSAGE,
        function_proto,
        false,
    )?;
    def_gc(scope, global, "postMessage", pm_fn, true, true, true)?;
    let pm_deliver = make_fn(
        scope,
        "postMessageDeliver",
        2,
        N_WINDOW_POST_MESSAGE_DELIVER,
        function_proto,
        false,
    )?;
    def_gc(
        scope,
        cache,
        KEY_POST_MSG_DELIVER,
        pm_deliver,
        false,
        false,
        false,
    )?;

    // 4. FontFace + FontFaceSet mutations (CSS Font Loading 3 §2.1, §3.1).
    install_font_face(
        scope,
        global,
        cache,
        object_proto,
        string_proto,
        function_proto,
        font_set_proto,
    )?;

    // 5. PerformanceObserver (W3C Performance Timeline §3).
    install_perf_observer(
        scope,
        global,
        cache,
        object_proto,
        string_proto,
        function_proto,
    )?;

    // 6. DOMMatrixReadOnly & DOMMatrix (Geometry Interfaces 1 §3).
    install_dom_matrix(
        scope,
        global,
        cache,
        object_proto,
        string_proto,
        function_proto,
    )?;

    // 7. TextEncoderStream & TextDecoderStream (WHATWG Encoding §8.5–§8.6).
    install_text_streams(
        scope,
        global,
        cache,
        object_proto,
        string_proto,
        function_proto,
    )?;

    Ok(())
}

fn def_tag<'gc>(
    scope: &mut GcScope<'gc>,
    proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    tag_name: &str,
) -> Result<(), GcError> {
    let tag = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_STRING);
        cell.set_proto(token.field(string_proto));
        cell.assign_text(tag_name);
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

fn alloc_ctor<'gc>(
    scope: &mut GcScope<'gc>,
    name: &str,
    length: f64,
    id: u32,
    proto: Gc<'gc, JsCell>,
    ctor_proto: Gc<'gc, JsCell>,
) -> Result<Gc<'gc, JsCell>, GcError> {
    let ctor = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_FUNCTION);
        cell.set_constructable(true);
        cell.set_native_id(id);
        cell.set_length(length);
        cell.assign_name(name);
        cell.set_proto(token.field(ctor_proto));
        cell
    })?;
    // Spec: WHATWG Web IDL §3.7.1: a function object has an own `length`
    // data property. Manually allocated constructors must define it too.
    crate::native::def_num(
        scope,
        ctor,
        "length",
        crate::value::float_bits(length),
        false,
        false,
        true,
    )?;
    def_gc(scope, ctor, "prototype", proto, false, false, false)?;
    def_gc(scope, proto, "constructor", ctor, true, false, true)?;
    Ok(ctor)
}

#[allow(clippy::too_many_arguments)]
fn install_screen<'gc>(
    scope: &mut GcScope<'gc>,
    global: Gc<'gc, JsCell>,
    cache: Gc<'gc, JsCell>,
    object_proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
    event_target_proto: Gc<'gc, JsCell>,
) -> Result<(), GcError> {
    let orient_proto = scope.alloc_with(|token| {
        let mut c = JsCell::blank(KIND_ORDINARY);
        c.set_proto(token.field(event_target_proto));
        c
    })?;
    def_tag(scope, orient_proto, string_proto, "ScreenOrientation")?;
    let angle_get = make_fn(scope, "get angle", 0, N_SCREEN_ZERO, function_proto, false)?;
    let type_get = make_fn(
        scope,
        "get type",
        0,
        N_SCREEN_ORIENTATION_TYPE,
        function_proto,
        false,
    )?;
    def_accessor_pair(scope, orient_proto, "angle", Some(angle_get), None)?;
    def_accessor_pair(scope, orient_proto, "type", Some(type_get), None)?;
    let orient_ctor = alloc_ctor(
        scope,
        "ScreenOrientation",
        0.0,
        N_ILLEGAL_CTOR,
        orient_proto,
        function_proto,
    )?;
    def_gc(
        scope,
        global,
        "ScreenOrientation",
        orient_ctor,
        true,
        false,
        true,
    )?;
    // Spec: W3C Screen Orientation API §4 (`ScreenOrientation : EventTarget`).
    let orient_inst = scope.alloc_with(|token| {
        let mut c = JsCell::blank(KIND_DOM_EVENT_TARGET);
        c.set_proto(token.field(orient_proto));
        c.assign_text(KEY_SCREEN_ORIENTATION);
        c
    })?;
    def_gc(
        scope,
        cache,
        KEY_SCREEN_ORIENTATION,
        orient_inst,
        false,
        false,
        false,
    )?;

    let screen_proto = scope.alloc_with(|token| {
        let mut c = JsCell::blank(KIND_ORDINARY);
        c.set_proto(token.field(object_proto));
        c
    })?;
    def_tag(scope, screen_proto, string_proto, "Screen")?;
    for (name, id) in [
        ("width", N_SCREEN_WIDTH),
        ("height", N_SCREEN_HEIGHT),
        ("availWidth", N_SCREEN_WIDTH),
        ("availHeight", N_SCREEN_HEIGHT),
        ("colorDepth", N_SCREEN_COLOR_DEPTH),
        ("pixelDepth", N_SCREEN_COLOR_DEPTH),
        ("availLeft", N_SCREEN_ZERO),
        ("availTop", N_SCREEN_ZERO),
        ("orientation", N_SCREEN_ORIENTATION),
    ] {
        let g = make_fn(scope, &format!("get {name}"), 0, id, function_proto, false)?;
        def_accessor_pair(scope, screen_proto, name, Some(g), None)?;
    }
    let screen_ctor = alloc_ctor(
        scope,
        "Screen",
        0.0,
        N_ILLEGAL_CTOR,
        screen_proto,
        function_proto,
    )?;
    def_gc(scope, global, "Screen", screen_ctor, true, false, true)?;
    let screen_inst = scope.alloc_with(|token| {
        let mut c = JsCell::blank(KIND_ORDINARY);
        c.set_proto(token.field(screen_proto));
        c
    })?;
    def_gc(
        scope,
        cache,
        KEY_SCREEN_SINGLETON,
        screen_inst,
        false,
        false,
        false,
    )?;
    let screen_get = make_fn(scope, "get screen", 0, N_SCREEN_GET, function_proto, false)?;
    let screen_set = make_fn(
        scope,
        "set screen",
        1,
        N_REPLACE_SCREEN,
        function_proto,
        false,
    )?;
    def_accessor_pair(scope, global, "screen", Some(screen_get), Some(screen_set))?;
    Ok(())
}

fn install_font_face<'gc>(
    scope: &mut GcScope<'gc>,
    global: Gc<'gc, JsCell>,
    cache: Gc<'gc, JsCell>,
    object_proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
    font_set_proto: Gc<'gc, JsCell>,
) -> Result<(), GcError> {
    let ff_proto = scope.alloc_with(|token| {
        let mut c = JsCell::blank(KIND_ORDINARY);
        c.set_proto(token.field(object_proto));
        c
    })?;
    def_tag(scope, ff_proto, string_proto, "FontFace")?;
    let load_fn = make_fn(scope, "load", 0, N_FONT_FACE_LOAD, function_proto, false)?;
    def_gc(scope, ff_proto, "load", load_fn, true, true, true)?;
    let ff_ctor = alloc_ctor(
        scope,
        "FontFace",
        2.0,
        N_FONT_FACE_CTOR,
        ff_proto,
        function_proto,
    )?;
    def_gc(scope, global, "FontFace", ff_ctor, true, false, true)?;
    def_gc(
        scope,
        cache,
        KEY_FONT_FACE_PROTO,
        ff_proto,
        false,
        false,
        false,
    )?;

    for (name, len, id) in [
        ("add", 1, N_FONT_SET_ADD),
        ("delete", 1, N_FONT_SET_DELETE),
        ("clear", 0, N_FONT_SET_CLEAR),
    ] {
        let f = make_fn(scope, name, len, id, function_proto, false)?;
        def_gc(scope, font_set_proto, name, f, true, true, true)?;
    }
    Ok(())
}

fn install_perf_observer<'gc>(
    scope: &mut GcScope<'gc>,
    global: Gc<'gc, JsCell>,
    cache: Gc<'gc, JsCell>,
    object_proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
) -> Result<(), GcError> {
    let po_proto = scope.alloc_with(|token| {
        let mut c = JsCell::blank(KIND_ORDINARY);
        c.set_proto(token.field(object_proto));
        c
    })?;
    def_tag(scope, po_proto, string_proto, "PerformanceObserver")?;
    for (name, len, id) in [
        ("observe", 1, N_PERF_OBS_OBSERVE),
        ("disconnect", 0, N_PERF_OBS_DISCONNECT),
        ("takeRecords", 0, N_PERF_OBS_TAKE_RECORDS),
    ] {
        let f = make_fn(scope, name, len, id, function_proto, false)?;
        def_gc(scope, po_proto, name, f, true, true, true)?;
    }
    let po_ctor = alloc_ctor(
        scope,
        "PerformanceObserver",
        1.0,
        N_PERF_OBS_CTOR,
        po_proto,
        function_proto,
    )?;
    let supported_get = make_fn(
        scope,
        "get supportedEntryTypes",
        0,
        N_PERF_OBS_SUPPORTED,
        function_proto,
        false,
    )?;
    def_accessor_pair(
        scope,
        po_ctor,
        "supportedEntryTypes",
        Some(supported_get),
        None,
    )?;
    def_gc(
        scope,
        global,
        "PerformanceObserver",
        po_ctor,
        true,
        false,
        true,
    )?;
    def_gc(
        scope,
        cache,
        KEY_PERF_OBS_PROTO,
        po_proto,
        false,
        false,
        false,
    )?;
    Ok(())
}

fn install_dom_matrix<'gc>(
    scope: &mut GcScope<'gc>,
    global: Gc<'gc, JsCell>,
    cache: Gc<'gc, JsCell>,
    object_proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
) -> Result<(), GcError> {
    let ro_proto = scope.alloc_with(|token| {
        let mut c = JsCell::blank(KIND_ORDINARY);
        c.set_proto(token.field(object_proto));
        c
    })?;
    def_tag(scope, ro_proto, string_proto, "DOMMatrixReadOnly")?;

    let rw_proto = scope.alloc_with(|token| {
        let mut c = JsCell::blank(KIND_ORDINARY);
        c.set_proto(token.field(ro_proto));
        c
    })?;
    def_tag(scope, rw_proto, string_proto, "DOMMatrix")?;

    // Component accessors (Geometry Interfaces 1 §3.1): m11..m44 and 2D aliases a..f.
    let components: &[(&str, u32)] = &[
        ("a", 0),
        ("b", 1),
        ("c", 4),
        ("d", 5),
        ("e", 12),
        ("f", 13),
        ("m11", 0),
        ("m12", 1),
        ("m13", 2),
        ("m14", 3),
        ("m21", 4),
        ("m22", 5),
        ("m23", 6),
        ("m24", 7),
        ("m31", 8),
        ("m32", 9),
        ("m33", 10),
        ("m34", 11),
        ("m41", 12),
        ("m42", 13),
        ("m43", 14),
        ("m44", 15),
    ];
    for &(name, idx) in components {
        let g = make_fn(
            scope,
            &format!("get {name}"),
            0,
            N_DM_COMP_GET_BASE + idx,
            function_proto,
            false,
        )?;
        def_accessor_pair(scope, ro_proto, name, Some(g), None)?;
        let s = make_fn(
            scope,
            &format!("set {name}"),
            1,
            N_DM_COMP_SET_BASE + idx,
            function_proto,
            false,
        )?;
        def_accessor_pair(scope, rw_proto, name, Some(g), Some(s))?;
    }
    for (name, id) in [
        ("is2D", N_DOM_MATRIX_IS2D),
        ("isIdentity", N_DOM_MATRIX_IS_IDENTITY),
    ] {
        let g = make_fn(scope, &format!("get {name}"), 0, id, function_proto, false)?;
        def_accessor_pair(scope, ro_proto, name, Some(g), None)?;
    }

    for (name, len, id) in [
        ("translate", 0, N_DOM_MATRIX_TRANSLATE),
        ("scale", 0, N_DOM_MATRIX_SCALE),
        ("scaleNonUniform", 0, N_DOM_MATRIX_SCALE),
        ("scale3d", 0, N_DOM_MATRIX_SCALE3D),
        ("rotate", 0, N_DOM_MATRIX_ROTATE),
        ("rotateFromVector", 0, N_DOM_MATRIX_ROTATE_VEC),
        ("rotateAxisAngle", 0, N_DOM_MATRIX_ROTATE_AXIS),
        ("skewX", 0, N_DOM_MATRIX_SKEW_X),
        ("skewY", 0, N_DOM_MATRIX_SKEW_Y),
        ("multiply", 0, N_DOM_MATRIX_MULTIPLY),
        ("flipX", 0, N_DOM_MATRIX_FLIP_X),
        ("flipY", 0, N_DOM_MATRIX_FLIP_Y),
        ("inverse", 0, N_DOM_MATRIX_INVERSE),
        ("transformPoint", 0, N_DOM_MATRIX_TRANSFORM_POINT),
        ("toFloat32Array", 0, N_DOM_MATRIX_TO_F32),
        ("toFloat64Array", 0, N_DOM_MATRIX_TO_F64),
        ("toJSON", 0, N_DOM_MATRIX_TO_JSON),
        ("toString", 0, N_DOM_MATRIX_TO_STRING),
    ] {
        let f = make_fn(scope, name, len, id, function_proto, false)?;
        def_gc(scope, ro_proto, name, f, true, true, true)?;
    }

    for (name, len, id) in [
        ("translateSelf", 0, N_DOM_MATRIX_TRANSLATE_SELF),
        ("scaleSelf", 0, N_DOM_MATRIX_SCALE_SELF),
        ("scale3dSelf", 0, N_DOM_MATRIX_SCALE3D_SELF),
        ("rotateSelf", 0, N_DOM_MATRIX_ROTATE_SELF),
        ("rotateFromVectorSelf", 0, N_DOM_MATRIX_ROTATE_VEC_SELF),
        ("rotateAxisAngleSelf", 0, N_DOM_MATRIX_ROTATE_AXIS_SELF),
        ("skewXSelf", 0, N_DOM_MATRIX_SKEW_X_SELF),
        ("skewYSelf", 0, N_DOM_MATRIX_SKEW_Y_SELF),
        ("multiplySelf", 0, N_DOM_MATRIX_MULTIPLY_SELF),
        ("preMultiplySelf", 0, N_DOM_MATRIX_PRE_MULTIPLY_SELF),
        ("invertSelf", 0, N_DOM_MATRIX_INVERT_SELF),
        ("setMatrixValue", 1, N_DOM_MATRIX_SET_VALUE),
    ] {
        let f = make_fn(scope, name, len, id, function_proto, false)?;
        def_gc(scope, rw_proto, name, f, true, true, true)?;
    }

    let ro_ctor = alloc_ctor(
        scope,
        "DOMMatrixReadOnly",
        0.0,
        N_DOM_MATRIX_RO_CTOR,
        ro_proto,
        function_proto,
    )?;
    let rw_ctor = alloc_ctor(
        scope,
        "DOMMatrix",
        0.0,
        N_DOM_MATRIX_CTOR,
        rw_proto,
        ro_ctor,
    )?;
    for ctor in [ro_ctor, rw_ctor] {
        for (name, len, id) in [
            ("fromMatrix", 0, N_DOM_MATRIX_FROM_MATRIX),
            ("fromFloat32Array", 1, N_DOM_MATRIX_FROM_F32),
            ("fromFloat64Array", 1, N_DOM_MATRIX_FROM_F64),
        ] {
            let f = make_fn(scope, name, len, id, function_proto, false)?;
            def_gc(scope, ctor, name, f, true, true, true)?;
        }
    }
    def_gc(
        scope,
        global,
        "DOMMatrixReadOnly",
        ro_ctor,
        true,
        false,
        true,
    )?;
    def_gc(scope, global, "DOMMatrix", rw_ctor, true, false, true)?;
    def_gc(scope, global, "WebKitCSSMatrix", rw_ctor, true, false, true)?;
    // Spec: Geometry Interfaces §3, `[LegacyWindowAlias=SVGMatrix]`.
    def_gc(scope, global, "SVGMatrix", rw_ctor, true, false, true)?;
    def_gc(scope, cache, KEY_DM_RO_PROTO, ro_proto, false, false, false)?;
    def_gc(scope, cache, KEY_DM_PROTO, rw_proto, false, false, false)?;
    Ok(())
}

fn install_text_streams<'gc>(
    scope: &mut GcScope<'gc>,
    global: Gc<'gc, JsCell>,
    cache: Gc<'gc, JsCell>,
    object_proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
) -> Result<(), GcError> {
    let enc_proto = scope.alloc_with(|token| {
        let mut c = JsCell::blank(KIND_ORDINARY);
        c.set_proto(token.field(object_proto));
        c
    })?;
    def_tag(scope, enc_proto, string_proto, "TextEncoderStream")?;
    let enc_ctor = alloc_ctor(
        scope,
        "TextEncoderStream",
        0.0,
        N_TEXT_ENC_STREAM_CTOR,
        enc_proto,
        function_proto,
    )?;
    def_gc(
        scope,
        global,
        "TextEncoderStream",
        enc_ctor,
        true,
        false,
        true,
    )?;
    def_gc(scope, cache, KEY_TES_PROTO, enc_proto, false, false, false)?;

    let dec_proto = scope.alloc_with(|token| {
        let mut c = JsCell::blank(KIND_ORDINARY);
        c.set_proto(token.field(object_proto));
        c
    })?;
    def_tag(scope, dec_proto, string_proto, "TextDecoderStream")?;
    let dec_ctor = alloc_ctor(
        scope,
        "TextDecoderStream",
        0.0,
        N_TEXT_DEC_STREAM_CTOR,
        dec_proto,
        function_proto,
    )?;
    def_gc(
        scope,
        global,
        "TextDecoderStream",
        dec_ctor,
        true,
        false,
        true,
    )?;
    def_gc(scope, cache, KEY_TDS_PROTO, dec_proto, false, false, false)?;
    for (key, name, len, id) in [
        (KEY_TS_START, "start", 1, N_TEXT_STREAM_START),
        (KEY_TS_GET_WRITER, "getWriter", 0, N_TEXT_STREAM_GET_WRITER),
        (KEY_TS_WRITE, "write", 1, N_TEXT_STREAM_WRITER_WRITE),
        (KEY_TS_CLOSE, "close", 0, N_TEXT_STREAM_WRITER_CLOSE),
        (KEY_TS_ABORT, "abort", 1, N_TEXT_STREAM_WRITER_ABORT),
        (
            KEY_TS_RELEASE,
            "releaseLock",
            0,
            N_TEXT_STREAM_WRITER_RELEASE,
        ),
    ] {
        let f = make_fn(scope, name, len, id, function_proto, false)?;
        def_gc(scope, cache, key, f, false, false, false)?;
    }
    Ok(())
}

/// Web IDL §3.3.13 `[Replaceable]` setter: replaces the accessor on `this`
/// (defaulting to the global object) with a writable, enumerable, configurable
/// own data property.
fn replaceable_set<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    name: &str,
    value: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let target = crate::exec::window_extra::window_this(vm, this, false)?;
    let Some(cell) = target.cell else {
        return Err(vm.type_error("Illegal invocation"));
    };
    vm.def_val(cell, &PKey::Str(name.into()), value, true, true, true)?;
    Ok(Val::undef())
}

fn require_brand<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    brand: u32,
) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
    let Some(cell) = this.cell else {
        return Err(vm.type_error("Illegal invocation"));
    };
    if vm.scope.get(cell).map_err(fail_gc)?.primitive_id() != brand {
        return Err(vm.type_error("Illegal invocation"));
    }
    Ok(cell)
}

// --- window.postMessage (WHATWG HTML §9.4.3) ---

fn window_post_message<'gc>(
    vm: &mut Interp<'gc>,
    args: &[Val<'gc>],
) -> Result<Val<'gc>, Fail<'gc>> {
    let Some(&message) = args.first() else {
        return Err(vm.type_error(
            "Failed to execute 'postMessage': 1 argument required, but only 0 present.",
        ));
    };
    let target_origin = if let Some(&second) = args.get(1) {
        if vm.is_undefined(second) {
            "/".to_owned()
        } else if vm.is_object(second)? {
            let opt = vm.get_str(second, "targetOrigin")?;
            if vm.is_undefined(opt) {
                "/".to_owned()
            } else {
                vm.to_string(opt)?
            }
        } else {
            vm.to_string(second)?
        }
    } else {
        "/".to_owned()
    };

    let current = vm.nav_current_url()?;
    let current_origin = current.origin().serialize();
    if target_origin != "*" && target_origin != "/" {
        let Ok(parsed) = ParsedUrl::parse(&target_origin) else {
            return Err(vm.dom_exception(
                "SyntaxError",
                "Failed to execute 'postMessage': Invalid target origin.",
            ));
        };
        if parsed.origin().serialize() != current_origin {
            return Ok(Val::undef());
        }
    }

    vm.with_native_roots(|vm| {
        let cloned = vm.structured_clone(message, Val::undef())?;
        let cloned_root = vm.root_native(cloned);
        let origin_str = vm.new_string(&current_origin)?;
        let origin_root = vm.root_native(origin_str);
        let cache = vm.dom_cache_value()?;
        let deliver_fn = vm.get_str(cache, KEY_POST_MSG_DELIVER)?;
        if !vm.is_callable(deliver_fn)? {
            return Err(host("missing postMessage delivery callback"));
        }
        vm.queue_event_loop_task(deliver_fn, &[cloned_root.get(vm), origin_root.get(vm)])?;
        Ok(Val::undef())
    })
}

fn window_post_message_deliver<'gc>(
    vm: &mut Interp<'gc>,
    data: Val<'gc>,
    origin: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    vm.with_native_roots(|vm| {
        let data_root = vm.root_native(data);
        let origin_root = vm.root_native(origin);
        let event_proto = vm
            .scope
            .handle_from_named_root::<JsCell>(DOM_MESSAGE_EVENT_PROTO_ROOT)
            .map_err(fail_gc)?;
        let time_stamp = vm.dom_event_next_time_stamp()?;
        let event_cell = vm.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_DOM_EVENT);
            cell.set_proto(token.field(event_proto));
            cell.set_primitive_id(FLAG_INITIALIZED | FLAG_TRUSTED);
            cell.set_number(time_stamp);
            cell.assign_text("message");
            cell
        })?;
        let event = vm.root_native(Val::from_cell(event_cell));
        vm.dom_event_attach_own_is_trusted(event.get(vm))?;
        // `MessageEvent.data` is a prototype getter over the event's hidden
        // detail slot (WHATWG HTML §7.3.2); assigning through [[Set]] would
        // hit the getter-only accessor on the prototype.
        vm.dom_event_set_detail(event_cell, data_root.get(vm))?;
        vm.dom_ui_store(event_cell, "\0origin", origin_root.get(vm))?;
        let empty = vm.new_string("")?;
        vm.dom_ui_store(event_cell, "\0lastEventId", empty)?;
        let win = vm.window_object()?;
        vm.dom_ui_store(event_cell, "\0source", win)?;
        let ports = vm.new_array()?;
        vm.dom_ui_store(event_cell, "\0ports", ports)?;
        vm.dom_dispatch_path_host_trusted(event.get(vm), &[WINDOW_TARGET_KEY.to_owned()])?;
        Ok(Val::undef())
    })
}

// --- FontFace (CSS Font Loading 3 §2.1) ---

fn font_face_ctor<'gc>(
    vm: &mut Interp<'gc>,
    args: &[Val<'gc>],
    new_target: Val<'gc>,
    construct: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    if !construct {
        return Err(vm.type_error("Constructor FontFace requires 'new'"));
    }
    if args.len() < 2 {
        return Err(vm.type_error("Failed to construct 'FontFace': 2 arguments required."));
    }
    let family = vm.to_string(args[0])?;
    let desc = args.get(2).copied().unwrap_or_else(Val::undef);
    let read_opt = |vm: &mut Interp<'gc>, key: &str, default: &str| -> Result<String, Fail<'gc>> {
        if vm.is_nullish(desc) || !vm.is_object(desc)? {
            return Ok(default.to_owned());
        }
        let v = vm.get_str(desc, key)?;
        if vm.is_undefined(v) {
            Ok(default.to_owned())
        } else {
            vm.to_string(v)
        }
    };
    let mut attributes = vec![family];
    for (attribute, _, default) in FONT_FACE_ATTRIBUTES.into_iter().skip(1) {
        attributes.push(read_opt(vm, attribute, default)?);
    }
    new_font_face(vm, &attributes, Some(new_target))
}

/// The `FontFace` descriptor attributes: attribute name, `@font-face`
/// descriptor name and initial value (CSS Font Loading 3 §2.1).
pub(super) const FONT_FACE_ATTRIBUTES: [(&str, &str, &str); 9] = [
    ("family", "font-family", ""),
    ("style", "font-style", "normal"),
    ("weight", "font-weight", "normal"),
    ("stretch", "font-stretch", "normal"),
    ("unicodeRange", "unicode-range", "U+0-10FFFF"),
    ("variant", "font-variant", "normal"),
    ("featureSettings", "font-feature-settings", "normal"),
    ("variationSettings", "font-variation-settings", "normal"),
    ("display", "font-display", "auto"),
];

/// An unloaded `FontFace` whose attributes are `values`, in
/// [`FONT_FACE_ATTRIBUTES`] order.
pub(super) fn new_font_face<'gc>(
    vm: &mut Interp<'gc>,
    values: &[String],
    new_target: Option<Val<'gc>>,
) -> Result<Val<'gc>, Fail<'gc>> {
    vm.with_native_roots(|vm| {
        let cache = vm.dom_cache_value()?;
        let proto = vm
            .get_str(cache, KEY_FONT_FACE_PROTO)?
            .cell()
            .ok_or_else(|| host("missing FontFace.prototype"))?;
        let loaded_promise = vm.new_async_promise()?;
        let promise_root = vm.root_cell(loaded_promise);
        let promise_cell = promise_root.get(vm);
        let cell = vm.alloc_with(|token| {
            let mut obj = JsCell::blank(KIND_ORDINARY);
            obj.set_proto(token.field(proto));
            obj.set_primitive_id(BRAND_FONT_FACE);
            obj.set_target(token.field(promise_cell));
            obj
        })?;
        let inst = match new_target {
            Some(new_target) => apply_new_target(vm, Val::from_cell(cell), new_target)?,
            None => Val::from_cell(cell),
        };
        let inst_root = vm.root_native(inst);
        let status = "unloaded".to_owned();
        for (name, value) in FONT_FACE_ATTRIBUTES
            .iter()
            .map(|(attribute, _, _)| *attribute)
            .zip(values)
            .chain([("status", &status)])
        {
            let s = vm.new_string(value)?;
            vm.set_str(inst_root.get(vm), name, s, true)?;
        }
        vm.set_str(
            inst_root.get(vm),
            "loaded",
            Val::from_cell(promise_root.get(vm)),
            true,
        )?;
        Ok(inst_root.get(vm))
    })
}

fn font_face_load<'gc>(vm: &mut Interp<'gc>, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    let cell = require_brand(vm, this, BRAND_FONT_FACE)?;
    vm.with_native_roots(|vm| {
        let this_root = vm.root_native(this);
        let promise = vm
            .scope
            .read_field(cell, |c| c.target())
            .map_err(fail_gc)?
            .ok_or_else(|| host("FontFace missing loaded promise"))?;
        let promise_root = vm.root_cell(promise);
        let loaded_s = vm.new_string("loaded")?;
        vm.set_str(this_root.get(vm), "status", loaded_s, true)?;
        vm.resolve_promise(promise_root.get(vm), this_root.get(vm))?;
        Ok(Val::from_cell(promise_root.get(vm)))
    })
}

// --- PerformanceObserver (W3C Performance Timeline §3) ---

fn perf_obs_ctor<'gc>(
    vm: &mut Interp<'gc>,
    args: &[Val<'gc>],
    new_target: Val<'gc>,
    construct: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    if !construct {
        return Err(vm.type_error("Constructor PerformanceObserver requires 'new'"));
    }
    let Some(&callback) = args.first() else {
        return Err(
            vm.type_error("Failed to construct 'PerformanceObserver': 1 argument required.")
        );
    };
    if !vm.is_callable(callback)? {
        return Err(vm.type_error("PerformanceObserver callback is not callable"));
    }
    let cache = vm.dom_cache_value()?;
    let proto = vm
        .get_str(cache, KEY_PERF_OBS_PROTO)?
        .cell()
        .ok_or_else(|| host("missing PerformanceObserver.prototype"))?;
    let cell = vm.alloc_with(|token| {
        let mut obj = JsCell::blank(KIND_ORDINARY);
        obj.set_proto(token.field(proto));
        obj.set_primitive_id(BRAND_PERF_OBS);
        obj
    })?;
    apply_new_target(vm, Val::from_cell(cell), new_target)
}

fn perf_obs_observe<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    options: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    require_brand(vm, this, BRAND_PERF_OBS)?;
    if vm.is_nullish(options) || !vm.is_object(options)? {
        return Err(vm.type_error("PerformanceObserver.observe requires an options dictionary"));
    }
    let entry_types = vm.get_str(options, "entryTypes")?;
    let has_entry_types = !vm.is_undefined(entry_types);
    let ty = vm.get_str(options, "type")?;
    let has_type = !vm.is_undefined(ty);
    if !has_entry_types && !has_type {
        return Err(
            vm.type_error("PerformanceObserver.observe requires either 'entryTypes' or 'type'")
        );
    }
    Ok(Val::undef())
}

fn perf_obs_supported_types<'gc>(vm: &mut Interp<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    vm.with_native_roots(|vm| {
        let arr = vm.new_array()?;
        let arr_root = vm.root_native(arr);
        for (i, ty) in ["mark", "measure", "navigation", "resource", "paint"]
            .iter()
            .enumerate()
        {
            let s = vm.new_string(ty)?;
            vm.set_str(arr_root.get(vm), &i.to_string(), s, true)?;
        }
        Ok(arr_root.get(vm))
    })
}

// --- DOMMatrixReadOnly & DOMMatrix (Geometry Interfaces 1 §3) ---

const IDENTITY: [f64; 16] = [
    1.0, 0.0, 0.0, 0.0, // col 1: m11..m14
    0.0, 1.0, 0.0, 0.0, // col 2: m21..m24
    0.0, 0.0, 1.0, 0.0, // col 3: m31..m34
    0.0, 0.0, 0.0, 1.0, // col 4: m41..m44
];

fn mat_from_2d(a: f64, b: f64, c: f64, d: f64, e: f64, f: f64) -> [f64; 16] {
    [
        a, b, 0.0, 0.0, c, d, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, e, f, 0.0, 1.0,
    ]
}

fn mat_is_identity(m: &[f64; 16]) -> bool {
    m.iter().zip(IDENTITY.iter()).all(|(&x, &y)| x == y)
}

fn mat_mul(a: &[f64; 16], b: &[f64; 16]) -> [f64; 16] {
    let mut out = [0.0; 16];
    for col in 0..4 {
        for row in 0..4 {
            let mut sum = 0.0;
            for k in 0..4 {
                sum += a[k * 4 + row] * b[col * 4 + k];
            }
            out[col * 4 + row] = sum;
        }
    }
    out
}

fn mat_invert(m: &[f64; 16]) -> Option<[f64; 16]> {
    let mut aug = [[0.0f64; 8]; 4];
    for r in 0..4 {
        for c in 0..4 {
            aug[r][c] = m[c * 4 + r];
        }
        aug[r][4 + r] = 1.0;
    }
    for col in 0..4 {
        let mut pivot_row = col;
        let mut max_val = aug[col][col].abs();
        for (r, row) in aug.iter().enumerate().skip(col + 1) {
            let v = row[col].abs();
            if v > max_val {
                max_val = v;
                pivot_row = r;
            }
        }
        if !max_val.is_finite() || max_val == 0.0 {
            return None;
        }
        if pivot_row != col {
            aug.swap(col, pivot_row);
        }
        let pivot = aug[col][col];
        for cell in &mut aug[col] {
            *cell /= pivot;
        }
        for r in 0..4 {
            if r == col {
                continue;
            }
            let factor = aug[r][col];
            if factor != 0.0 {
                let pivot_slice = aug[col];
                for (dst, src) in aug[r].iter_mut().zip(pivot_slice.iter()) {
                    *dst -= factor * src;
                }
            }
        }
    }
    let mut out = [0.0; 16];
    for r in 0..4 {
        for c in 0..4 {
            let v = aug[r][4 + c];
            if !v.is_finite() {
                return None;
            }
            out[c * 4 + r] = v;
        }
    }
    Some(out)
}

fn mat_rotate_axis(x: f64, y: f64, z: f64, angle_deg: f64) -> ([f64; 16], bool) {
    let len = (x * x + y * y + z * z).sqrt();
    if len == 0.0 || !len.is_finite() {
        return (IDENTITY, true);
    }
    let (nx, ny, nz) = (x / len, y / len, z / len);
    let rad = angle_deg.to_radians();
    let sc = (rad / 2.0).sin() * (rad / 2.0).cos();
    let sq = (rad / 2.0).sin().powi(2);
    let m = [
        1.0 - 2.0 * (ny * ny + nz * nz) * sq,
        2.0 * (nx * ny * sq + nz * sc),
        2.0 * (nx * nz * sq - ny * sc),
        0.0,
        2.0 * (nx * ny * sq - nz * sc),
        1.0 - 2.0 * (nx * nx + nz * nz) * sq,
        2.0 * (ny * nz * sq + nx * sc),
        0.0,
        2.0 * (nx * nz * sq + ny * sc),
        2.0 * (ny * nz * sq - nx * sc),
        1.0 - 2.0 * (nx * nx + ny * ny) * sq,
        0.0,
        0.0,
        0.0,
        0.0,
        1.0,
    ];
    (m, x == 0.0 && y == 0.0)
}

fn parse_css_angle_deg(raw: &str) -> Option<f64> {
    let s = raw.trim().to_ascii_lowercase();
    if let Some(v) = s.strip_suffix("deg") {
        v.trim().parse::<f64>().ok()
    } else if let Some(v) = s.strip_suffix("rad") {
        v.trim().parse::<f64>().ok().map(f64::to_degrees)
    } else if let Some(v) = s.strip_suffix("grad") {
        v.trim().parse::<f64>().ok().map(|g| g * 0.9)
    } else if let Some(v) = s.strip_suffix("turn") {
        v.trim().parse::<f64>().ok().map(|t| t * 360.0)
    } else if s == "0" {
        Some(0.0)
    } else {
        None
    }
}

fn parse_css_px(raw: &str) -> Option<f64> {
    let s = raw.trim().to_ascii_lowercase();
    if let Some(v) = s.strip_suffix("px") {
        v.trim().parse::<f64>().ok()
    } else if s == "0" {
        Some(0.0)
    } else {
        s.parse::<f64>().ok()
    }
}

/// Parses a CSS `<transform-list>` string into a 4x4 matrix and `is2D` flag
/// (Geometry Interfaces 1 §3.2).
fn parse_transform_string(input: &str) -> Result<([f64; 16], bool), &'static str> {
    let trimmed = input.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("none") {
        return Ok((IDENTITY, true));
    }
    let mut mat = IDENTITY;
    let mut is2d = true;
    let mut rest = trimmed;
    while !rest.is_empty() {
        let Some(open) = rest.find('(') else {
            return Err("invalid transform list");
        };
        let name = rest[..open].trim().to_ascii_lowercase();
        let after = &rest[open + 1..];
        let Some(close) = after.find(')') else {
            return Err("unclosed transform function");
        };
        let args_str = after[..close].trim();
        let parts: Vec<&str> = if args_str.is_empty() {
            Vec::new()
        } else {
            args_str.split(',').map(str::trim).collect()
        };
        let (step, step_2d) = match name.as_str() {
            "matrix" if parts.len() == 6 => {
                let nums: Option<Vec<f64>> = parts.iter().map(|p| p.parse::<f64>().ok()).collect();
                let n = nums.ok_or("invalid matrix() argument")?;
                (mat_from_2d(n[0], n[1], n[2], n[3], n[4], n[5]), true)
            }
            "matrix3d" if parts.len() == 16 => {
                let nums: Option<Vec<f64>> = parts.iter().map(|p| p.parse::<f64>().ok()).collect();
                let n = nums.ok_or("invalid matrix3d() argument")?;
                let mut m = [0.0; 16];
                m.copy_from_slice(&n);
                (m, false)
            }
            "translate" if matches!(parts.len(), 1 | 2) => {
                let tx = parse_css_px(parts[0]).ok_or("invalid translate x")?;
                let ty = if parts.len() == 2 {
                    parse_css_px(parts[1]).ok_or("invalid translate y")?
                } else {
                    0.0
                };
                (mat_from_2d(1.0, 0.0, 0.0, 1.0, tx, ty), true)
            }
            "translatex" if parts.len() == 1 => {
                let tx = parse_css_px(parts[0]).ok_or("invalid translateX")?;
                (mat_from_2d(1.0, 0.0, 0.0, 1.0, tx, 0.0), true)
            }
            "translatey" if parts.len() == 1 => {
                let ty = parse_css_px(parts[0]).ok_or("invalid translateY")?;
                (mat_from_2d(1.0, 0.0, 0.0, 1.0, 0.0, ty), true)
            }
            "translatez" if parts.len() == 1 => {
                let tz = parse_css_px(parts[0]).ok_or("invalid translateZ")?;
                let mut m = IDENTITY;
                m[14] = tz;
                (m, false)
            }
            "translate3d" if parts.len() == 3 => {
                let tx = parse_css_px(parts[0]).ok_or("invalid translate3d x")?;
                let ty = parse_css_px(parts[1]).ok_or("invalid translate3d y")?;
                let tz = parse_css_px(parts[2]).ok_or("invalid translate3d z")?;
                let mut m = IDENTITY;
                m[12] = tx;
                m[13] = ty;
                m[14] = tz;
                (m, false)
            }
            "scale" if matches!(parts.len(), 1 | 2) => {
                let sx = parts[0].parse::<f64>().map_err(|_| "invalid scale x")?;
                let sy = if parts.len() == 2 {
                    parts[1].parse::<f64>().map_err(|_| "invalid scale y")?
                } else {
                    sx
                };
                (mat_from_2d(sx, 0.0, 0.0, sy, 0.0, 0.0), true)
            }
            "scalex" if parts.len() == 1 => {
                let sx = parts[0].parse::<f64>().map_err(|_| "invalid scaleX")?;
                (mat_from_2d(sx, 0.0, 0.0, 1.0, 0.0, 0.0), true)
            }
            "scaley" if parts.len() == 1 => {
                let sy = parts[0].parse::<f64>().map_err(|_| "invalid scaleY")?;
                (mat_from_2d(1.0, 0.0, 0.0, sy, 0.0, 0.0), true)
            }
            "scalez" if parts.len() == 1 => {
                let sz = parts[0].parse::<f64>().map_err(|_| "invalid scaleZ")?;
                let mut m = IDENTITY;
                m[10] = sz;
                (m, false)
            }
            "scale3d" if parts.len() == 3 => {
                let sx = parts[0].parse::<f64>().map_err(|_| "invalid scale3d x")?;
                let sy = parts[1].parse::<f64>().map_err(|_| "invalid scale3d y")?;
                let sz = parts[2].parse::<f64>().map_err(|_| "invalid scale3d z")?;
                let mut m = IDENTITY;
                m[0] = sx;
                m[5] = sy;
                m[10] = sz;
                (m, false)
            }
            "rotate" | "rotatez" if parts.len() == 1 => {
                let deg = parse_css_angle_deg(parts[0]).ok_or("invalid rotate angle")?;
                let (m, _) = mat_rotate_axis(0.0, 0.0, 1.0, deg);
                (m, name == "rotate")
            }
            "rotatex" if parts.len() == 1 => {
                let deg = parse_css_angle_deg(parts[0]).ok_or("invalid rotateX")?;
                let (m, _) = mat_rotate_axis(1.0, 0.0, 0.0, deg);
                (m, false)
            }
            "rotatey" if parts.len() == 1 => {
                let deg = parse_css_angle_deg(parts[0]).ok_or("invalid rotateY")?;
                let (m, _) = mat_rotate_axis(0.0, 1.0, 0.0, deg);
                (m, false)
            }
            "skewx" if parts.len() == 1 => {
                let deg = parse_css_angle_deg(parts[0]).ok_or("invalid skewX")?;
                (
                    mat_from_2d(1.0, 0.0, deg.to_radians().tan(), 1.0, 0.0, 0.0),
                    true,
                )
            }
            "skewy" if parts.len() == 1 => {
                let deg = parse_css_angle_deg(parts[0]).ok_or("invalid skewY")?;
                (
                    mat_from_2d(1.0, deg.to_radians().tan(), 0.0, 1.0, 0.0, 0.0),
                    true,
                )
            }
            "skew" if matches!(parts.len(), 1 | 2) => {
                let ax = parse_css_angle_deg(parts[0]).ok_or("invalid skew x")?;
                let ay = if parts.len() == 2 {
                    parse_css_angle_deg(parts[1]).ok_or("invalid skew y")?
                } else {
                    0.0
                };
                (
                    mat_from_2d(
                        1.0,
                        ay.to_radians().tan(),
                        ax.to_radians().tan(),
                        1.0,
                        0.0,
                        0.0,
                    ),
                    true,
                )
            }
            "perspective" if parts.len() == 1 => {
                let d = parse_css_px(parts[0]).ok_or("invalid perspective")?;
                if d <= 0.0 {
                    return Err("perspective must be positive");
                }
                let mut m = IDENTITY;
                m[11] = -1.0 / d;
                (m, false)
            }
            _ => return Err("unsupported transform function"),
        };
        mat = mat_mul(&mat, &step);
        is2d = is2d && step_2d;
        rest = after[close + 1..].trim();
    }
    Ok((mat, is2d))
}

fn dm_alloc<'gc>(
    vm: &mut Interp<'gc>,
    m: [f64; 16],
    is2d: bool,
    mutable: bool,
    new_target: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    vm.with_native_roots(|vm| {
        let cache = vm.dom_cache_value()?;
        let proto_key = if mutable {
            KEY_DM_PROTO
        } else {
            KEY_DM_RO_PROTO
        };
        let proto = vm
            .get_str(cache, proto_key)?
            .cell()
            .ok_or_else(|| host("missing DOMMatrix prototype"))?;
        let cell = vm.alloc_with(|token| {
            let mut obj = JsCell::blank(KIND_ORDINARY);
            obj.set_proto(token.field(proto));
            obj.set_primitive_id(if mutable {
                BRAND_DOM_MATRIX_MUT
            } else {
                BRAND_DOM_MATRIX
            });
            obj
        })?;
        let inst = apply_new_target(vm, Val::from_cell(cell), new_target)?;
        let inst_root = vm.root_native(inst);
        let arr = vm.new_array()?;
        let arr_root = vm.root_native(arr);
        for (i, &val) in m.iter().enumerate() {
            vm.set_str(arr_root.get(vm), &i.to_string(), Val::number(val), true)?;
        }
        vm.set_str(inst_root.get(vm), SLOT_DM_ELEMS, arr_root.get(vm), true)?;
        vm.set_str(inst_root.get(vm), SLOT_DM_IS2D, Val::bool(is2d), true)?;
        Ok(inst_root.get(vm))
    })
}

fn dm_read<'gc>(vm: &mut Interp<'gc>, this: Val<'gc>) -> Result<([f64; 16], bool), Fail<'gc>> {
    let Some(cell) = this.cell else {
        return Err(vm.type_error("Illegal invocation"));
    };
    let brand = vm.scope.get(cell).map_err(fail_gc)?.primitive_id();
    if brand != BRAND_DOM_MATRIX && brand != BRAND_DOM_MATRIX_MUT {
        return Err(vm.type_error("Illegal invocation"));
    }
    let arr = vm.get_str(this, SLOT_DM_ELEMS)?;
    let mut m = IDENTITY;
    for (i, slot) in m.iter_mut().enumerate() {
        let v = vm.get_str(arr, &i.to_string())?;
        *slot = vm.to_number(v)?;
    }
    let is2d_val = vm.get_str(this, SLOT_DM_IS2D)?;
    let is2d = vm.to_boolean(is2d_val)?;
    Ok((m, is2d))
}

fn dm_write<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    m: [f64; 16],
    is2d: bool,
) -> Result<(), Fail<'gc>> {
    let Some(cell) = this.cell else {
        return Err(vm.type_error("Illegal invocation"));
    };
    if vm.scope.get(cell).map_err(fail_gc)?.primitive_id() != BRAND_DOM_MATRIX_MUT {
        return Err(vm.type_error("Illegal invocation"));
    }
    let arr = vm.get_str(this, SLOT_DM_ELEMS)?;
    for (i, &val) in m.iter().enumerate() {
        vm.set_str(arr, &i.to_string(), Val::number(val), true)?;
    }
    vm.set_str(this, SLOT_DM_IS2D, Val::bool(is2d), true)?;
    Ok(())
}

fn dm_read_init<'gc>(vm: &mut Interp<'gc>, init: Val<'gc>) -> Result<([f64; 16], bool), Fail<'gc>> {
    if vm.is_undefined(init) {
        return Ok((IDENTITY, true));
    }
    if vm.is_primitive_string(init)? {
        let s = vm.to_string(init)?;
        return parse_transform_string(&s).map_err(|msg| vm.dom_exception("SyntaxError", msg));
    }
    if !vm.is_object(init)? {
        return Err(vm.type_error("DOMMatrix init must be a string, sequence, or dictionary"));
    }
    // Array / TypedArray sequence of 6 or 16 numbers.
    let len_val = vm.get_str(init, "length")?;
    if !vm.is_undefined(len_val) {
        let len = usize::try_from(vm.to_index(len_val)?).unwrap_or(0);
        if len == 6 {
            let mut n = [0.0; 6];
            for (i, slot) in n.iter_mut().enumerate() {
                let v = vm.get_str(init, &i.to_string())?;
                *slot = vm.to_number(v)?;
            }
            return Ok((mat_from_2d(n[0], n[1], n[2], n[3], n[4], n[5]), true));
        }
        if len == 16 {
            let mut m = [0.0; 16];
            for (i, slot) in m.iter_mut().enumerate() {
                let v = vm.get_str(init, &i.to_string())?;
                *slot = vm.to_number(v)?;
            }
            return Ok((m, false));
        }
        return Err(vm.type_error("DOMMatrix sequence init must have length 6 or 16"));
    }
    dm_read_dict(vm, init)
}

fn dm_read_dict<'gc>(vm: &mut Interp<'gc>, dict: Val<'gc>) -> Result<([f64; 16], bool), Fail<'gc>> {
    if vm.is_nullish(dict) {
        return Ok((IDENTITY, true));
    }
    if !vm.is_object(dict)? {
        return Err(vm.type_error("DOMMatrixInit must be an object"));
    }
    let read_opt = |vm: &mut Interp<'gc>, key: &str| -> Result<Option<f64>, Fail<'gc>> {
        let v = vm.get_str(dict, key)?;
        if vm.is_undefined(v) {
            Ok(None)
        } else {
            Ok(Some(vm.to_number(v)?))
        }
    };
    let mut m = IDENTITY;
    let names = [
        "m11", "m12", "m13", "m14", "m21", "m22", "m23", "m24", "m31", "m32", "m33", "m34", "m41",
        "m42", "m43", "m44",
    ];
    for (i, name) in names.iter().enumerate() {
        if let Some(v) = read_opt(vm, name)? {
            m[i] = v;
        }
    }
    for (alias, idx) in [("a", 0), ("b", 1), ("c", 4), ("d", 5), ("e", 12), ("f", 13)] {
        if let Some(v) = read_opt(vm, alias)? {
            m[idx] = v;
        }
    }
    let is2d_val = vm.get_str(dict, "is2D")?;
    let has_3d = m[2] != 0.0
        || m[3] != 0.0
        || m[6] != 0.0
        || m[7] != 0.0
        || m[8] != 0.0
        || m[9] != 0.0
        || m[10] != 1.0
        || m[11] != 0.0
        || m[14] != 0.0
        || m[15] != 1.0;
    let is2d = if vm.is_undefined(is2d_val) {
        !has_3d
    } else {
        let explicit = vm.to_boolean(is2d_val)?;
        if explicit && has_3d {
            return Err(vm.type_error("DOMMatrixInit cannot have is2D=true with 3D components"));
        }
        explicit
    };
    Ok((m, is2d))
}

fn dm_ctor<'gc>(
    vm: &mut Interp<'gc>,
    args: &[Val<'gc>],
    new_target: Val<'gc>,
    construct: bool,
    mutable: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    if !construct {
        let name = if mutable {
            "DOMMatrix"
        } else {
            "DOMMatrixReadOnly"
        };
        return Err(vm.type_error(&format!("Constructor {name} requires 'new'")));
    }
    let (m, is2d) = dm_read_init(vm, args.first().copied().unwrap_or_else(Val::undef))?;
    dm_alloc(vm, m, is2d, mutable, new_target)
}

fn dm_is_mutable_ctor<'gc>(vm: &mut Interp<'gc>, ctor: Val<'gc>) -> Result<bool, Fail<'gc>> {
    let win = vm.window_object()?;
    let dm_ctor = vm.get_str(win, "DOMMatrix")?;
    vm.same_value(ctor, dm_ctor)
}

fn dm_from_matrix<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    other: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let mutable = dm_is_mutable_ctor(vm, this)?;
    let (m, is2d) = dm_read_dict(vm, other)?;
    dm_alloc(vm, m, is2d, mutable, Val::undef())
}

fn dm_from_float_array<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    arr: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let mutable = dm_is_mutable_ctor(vm, this)?;
    let (m, is2d) = dm_read_init(vm, arr)?;
    dm_alloc(vm, m, is2d, mutable, Val::undef())
}

fn dm_get_component<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    idx: usize,
) -> Result<Val<'gc>, Fail<'gc>> {
    let (m, _) = dm_read(vm, this)?;
    Ok(Val::number(m[idx]))
}

fn dm_set_component<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    idx: usize,
    value: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let (mut m, mut is2d) = dm_read(vm, this)?;
    let v = vm.to_number(value)?;
    m[idx] = v;
    if (matches!(idx, 2 | 3 | 6 | 7 | 8 | 9 | 11 | 14) && v != 0.0)
        || (matches!(idx, 10 | 15) && v != 1.0)
    {
        is2d = false;
    }
    dm_write(vm, this, m, is2d)?;
    Ok(Val::undef())
}

fn dm_finish<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    m: [f64; 16],
    is2d: bool,
    in_place: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    if in_place {
        dm_write(vm, this, m, is2d)?;
        Ok(this)
    } else {
        dm_alloc(vm, m, is2d, true, Val::undef())
    }
}

fn opt_num<'gc>(
    vm: &mut Interp<'gc>,
    args: &[Val<'gc>],
    idx: usize,
    default: f64,
) -> Result<f64, Fail<'gc>> {
    match args.get(idx).copied() {
        Some(v) if !vm.is_undefined(v) => vm.to_number(v),
        _ => Ok(default),
    }
}

fn dm_translate<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    args: &[Val<'gc>],
    in_place: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    let (m, is2d) = dm_read(vm, this)?;
    let tx = opt_num(vm, args, 0, 0.0)?;
    let ty = opt_num(vm, args, 1, 0.0)?;
    let tz = opt_num(vm, args, 2, 0.0)?;
    let mut t = IDENTITY;
    t[12] = tx;
    t[13] = ty;
    t[14] = tz;
    dm_finish(vm, this, mat_mul(&m, &t), is2d && tz == 0.0, in_place)
}

fn dm_scale<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    args: &[Val<'gc>],
    in_place: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    let (m, is2d) = dm_read(vm, this)?;
    let sx = opt_num(vm, args, 0, 1.0)?;
    let sy = opt_num(vm, args, 1, sx)?;
    let sz = opt_num(vm, args, 2, 1.0)?;
    let ox = opt_num(vm, args, 3, 0.0)?;
    let oy = opt_num(vm, args, 4, 0.0)?;
    let oz = opt_num(vm, args, 5, 0.0)?;
    let mut t1 = IDENTITY;
    t1[12] = ox;
    t1[13] = oy;
    t1[14] = oz;
    let mut sc = IDENTITY;
    sc[0] = sx;
    sc[5] = sy;
    sc[10] = sz;
    let mut t2 = IDENTITY;
    t2[12] = -ox;
    t2[13] = -oy;
    t2[14] = -oz;
    let out = mat_mul(&mat_mul(&mat_mul(&m, &t1), &sc), &t2);
    dm_finish(vm, this, out, is2d && sz == 1.0 && oz == 0.0, in_place)
}

fn dm_scale3d<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    args: &[Val<'gc>],
    in_place: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    let (m, is2d) = dm_read(vm, this)?;
    let s = opt_num(vm, args, 0, 1.0)?;
    let ox = opt_num(vm, args, 1, 0.0)?;
    let oy = opt_num(vm, args, 2, 0.0)?;
    let oz = opt_num(vm, args, 3, 0.0)?;
    let mut t1 = IDENTITY;
    t1[12] = ox;
    t1[13] = oy;
    t1[14] = oz;
    let mut sc = IDENTITY;
    sc[0] = s;
    sc[5] = s;
    sc[10] = s;
    let mut t2 = IDENTITY;
    t2[12] = -ox;
    t2[13] = -oy;
    t2[14] = -oz;
    let out = mat_mul(&mat_mul(&mat_mul(&m, &t1), &sc), &t2);
    dm_finish(vm, this, out, is2d && s == 1.0 && oz == 0.0, in_place)
}

fn dm_rotate<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    args: &[Val<'gc>],
    in_place: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    let (mut m, mut is2d) = dm_read(vm, this)?;
    let rx = opt_num(vm, args, 0, 0.0)?;
    let ry_arg = args.get(1).copied().unwrap_or_else(Val::undef);
    let rz_arg = args.get(2).copied().unwrap_or_else(Val::undef);
    let (ax, ay, az) = if vm.is_undefined(ry_arg) && vm.is_undefined(rz_arg) {
        (0.0, 0.0, rx)
    } else {
        (rx, opt_num(vm, args, 1, 0.0)?, opt_num(vm, args, 2, 0.0)?)
    };
    if ax != 0.0 || ay != 0.0 {
        is2d = false;
    }
    if az != 0.0 {
        let (r, _) = mat_rotate_axis(0.0, 0.0, 1.0, az);
        m = mat_mul(&m, &r);
    }
    if ay != 0.0 {
        let (r, _) = mat_rotate_axis(0.0, 1.0, 0.0, ay);
        m = mat_mul(&m, &r);
    }
    if ax != 0.0 {
        let (r, _) = mat_rotate_axis(1.0, 0.0, 0.0, ax);
        m = mat_mul(&m, &r);
    }
    dm_finish(vm, this, m, is2d, in_place)
}

fn dm_rotate_vec<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    args: &[Val<'gc>],
    in_place: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    let (m, is2d) = dm_read(vm, this)?;
    let x = opt_num(vm, args, 0, 0.0)?;
    let y = opt_num(vm, args, 1, 0.0)?;
    let out = if x == 0.0 && y == 0.0 {
        m
    } else {
        let (r, _) = mat_rotate_axis(0.0, 0.0, 1.0, y.atan2(x).to_degrees());
        mat_mul(&m, &r)
    };
    dm_finish(vm, this, out, is2d, in_place)
}

fn dm_rotate_axis<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    args: &[Val<'gc>],
    in_place: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    let (m, is2d) = dm_read(vm, this)?;
    let x = opt_num(vm, args, 0, 0.0)?;
    let y = opt_num(vm, args, 1, 0.0)?;
    let z = opt_num(vm, args, 2, 0.0)?;
    let angle = opt_num(vm, args, 3, 0.0)?;
    let (r, r2d) = mat_rotate_axis(x, y, z, angle);
    dm_finish(vm, this, mat_mul(&m, &r), is2d && r2d, in_place)
}

fn dm_skew<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    angle: Val<'gc>,
    is_x: bool,
    in_place: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    let (m, is2d) = dm_read(vm, this)?;
    let deg = if vm.is_undefined(angle) {
        0.0
    } else {
        vm.to_number(angle)?
    };
    let t = deg.to_radians().tan();
    let s = if is_x {
        mat_from_2d(1.0, 0.0, t, 1.0, 0.0, 0.0)
    } else {
        mat_from_2d(1.0, t, 0.0, 1.0, 0.0, 0.0)
    };
    dm_finish(vm, this, mat_mul(&m, &s), is2d, in_place)
}

fn dm_multiply<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    other: Val<'gc>,
    in_place: bool,
    pre: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    let (m, is2d) = dm_read(vm, this)?;
    let (o, o2d) = dm_read_dict(vm, other)?;
    let out = if pre {
        mat_mul(&o, &m)
    } else {
        mat_mul(&m, &o)
    };
    dm_finish(vm, this, out, is2d && o2d, in_place)
}

fn dm_flip<'gc>(vm: &mut Interp<'gc>, this: Val<'gc>, is_x: bool) -> Result<Val<'gc>, Fail<'gc>> {
    let (m, is2d) = dm_read(vm, this)?;
    let f = if is_x {
        mat_from_2d(-1.0, 0.0, 0.0, 1.0, 0.0, 0.0)
    } else {
        mat_from_2d(1.0, 0.0, 0.0, -1.0, 0.0, 0.0)
    };
    dm_finish(vm, this, mat_mul(&m, &f), is2d, false)
}

fn dm_inverse<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    in_place: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    let (m, is2d) = dm_read(vm, this)?;
    let (out, out_2d) = match mat_invert(&m) {
        Some(inv) => (inv, is2d),
        None => ([f64::NAN; 16], false),
    };
    dm_finish(vm, this, out, out_2d, in_place)
}

fn dm_transform_point<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    point: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let (m, _) = dm_read(vm, this)?;
    let (mut x, mut y, mut z, mut w) = (0.0, 0.0, 0.0, 1.0);
    if !vm.is_nullish(point) && vm.is_object(point)? {
        for (key, dst) in [("x", &mut x), ("y", &mut y), ("z", &mut z), ("w", &mut w)] {
            let v = vm.get_str(point, key)?;
            if !vm.is_undefined(v) {
                *dst = vm.to_number(v)?;
            }
        }
    }
    let ox = m[0] * x + m[4] * y + m[8] * z + m[12] * w;
    let oy = m[1] * x + m[5] * y + m[9] * z + m[13] * w;
    let oz = m[2] * x + m[6] * y + m[10] * z + m[14] * w;
    let ow = m[3] * x + m[7] * y + m[11] * z + m[15] * w;
    vm.with_native_roots(|vm| {
        let out = vm.new_object()?;
        let out_root = vm.root_native(out);
        for (k, v) in [("x", ox), ("y", oy), ("z", oz), ("w", ow)] {
            vm.set_str(out_root.get(vm), k, Val::number(v), true)?;
        }
        Ok(out_root.get(vm))
    })
}

fn dm_to_typed_array<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    ctor_name: &str,
) -> Result<Val<'gc>, Fail<'gc>> {
    let (m, _) = dm_read(vm, this)?;
    vm.with_native_roots(|vm| {
        let arr = vm.new_array()?;
        let arr_root = vm.root_native(arr);
        for (i, &val) in m.iter().enumerate() {
            vm.set_str(arr_root.get(vm), &i.to_string(), Val::number(val), true)?;
        }
        let win = vm.window_object()?;
        let ctor = vm.get_str(win, ctor_name)?;
        vm.invoke(ctor, Val::undef(), vec![arr_root.get(vm)], ctor, true)
    })
}

fn dm_to_json<'gc>(vm: &mut Interp<'gc>, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    let (m, is2d) = dm_read(vm, this)?;
    vm.with_native_roots(|vm| {
        let out = vm.new_object()?;
        let out_root = vm.root_native(out);
        for (k, v) in [
            ("a", m[0]),
            ("b", m[1]),
            ("c", m[4]),
            ("d", m[5]),
            ("e", m[12]),
            ("f", m[13]),
            ("m11", m[0]),
            ("m12", m[1]),
            ("m13", m[2]),
            ("m14", m[3]),
            ("m21", m[4]),
            ("m22", m[5]),
            ("m23", m[6]),
            ("m24", m[7]),
            ("m31", m[8]),
            ("m32", m[9]),
            ("m33", m[10]),
            ("m34", m[11]),
            ("m41", m[12]),
            ("m42", m[13]),
            ("m43", m[14]),
            ("m44", m[15]),
        ] {
            vm.set_str(out_root.get(vm), k, Val::number(v), true)?;
        }
        vm.set_str(out_root.get(vm), "is2D", Val::bool(is2d), true)?;
        vm.set_str(
            out_root.get(vm),
            "isIdentity",
            Val::bool(mat_is_identity(&m)),
            true,
        )?;
        Ok(out_root.get(vm))
    })
}

fn dm_to_string<'gc>(vm: &mut Interp<'gc>, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    let (m, is2d) = dm_read(vm, this)?;
    if m.iter().any(|v| !v.is_finite()) {
        return Err(vm.dom_exception("InvalidStateError", "DOMMatrix contains non-finite values"));
    }
    let fmt = |v: f64| {
        if v == 0.0 {
            "0".to_owned()
        } else {
            format!("{v}")
        }
    };
    let text = if is2d {
        format!(
            "matrix({}, {}, {}, {}, {}, {})",
            fmt(m[0]),
            fmt(m[1]),
            fmt(m[4]),
            fmt(m[5]),
            fmt(m[12]),
            fmt(m[13])
        )
    } else {
        let parts: Vec<String> = m.iter().map(|&v| fmt(v)).collect();
        format!("matrix3d({})", parts.join(", "))
    };
    vm.new_string(&text)
}

fn dm_set_value<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    value: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let _ = dm_read(vm, this)?;
    let s = vm.to_string(value)?;
    let (m, is2d) =
        parse_transform_string(&s).map_err(|msg| vm.dom_exception("SyntaxError", msg))?;
    dm_write(vm, this, m, is2d)?;
    Ok(this)
}

// --- TextEncoderStream & TextDecoderStream (WHATWG Encoding §8.5–§8.6) ---

fn text_stream_ctor<'gc>(
    vm: &mut Interp<'gc>,
    args: &[Val<'gc>],
    new_target: Val<'gc>,
    construct: bool,
    is_encoder: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    let name = if is_encoder {
        "TextEncoderStream"
    } else {
        "TextDecoderStream"
    };
    if !construct {
        return Err(vm.type_error(&format!("Constructor {name} requires 'new'")));
    }
    vm.with_native_roots(|vm| {
        let win = vm.window_object()?;
        let codec_ctor = vm.get_str(
            win,
            if is_encoder {
                "TextEncoder"
            } else {
                "TextDecoder"
            },
        )?;
        let codec = if is_encoder {
            vm.invoke(codec_ctor, Val::undef(), Vec::new(), codec_ctor, true)?
        } else {
            vm.invoke(codec_ctor, Val::undef(), args.to_vec(), codec_ctor, true)?
        };
        let codec_root = vm.root_native(codec);

        // Create a real ReadableStream whose start() captures its controller into `state`.
        let state = vm.new_object()?;
        let state_root = vm.root_native(state);
        vm.set_str(state_root.get(vm), "codec", codec_root.get(vm), true)?;
        vm.set_str(state_root.get(vm), "isEncoder", Val::bool(is_encoder), true)?;
        vm.set_str(state_root.get(vm), "locked", Val::bool(false), true)?;

        let cache = vm.dom_cache_value()?;
        let cache_root = vm.root_native(cache);
        let start_val = vm.get_str(cache_root.get(vm), KEY_TS_START)?;
        let source = vm.new_object()?;
        let source_root = vm.root_native(source);
        vm.set_str(source_root.get(vm), "start", start_val, true)?;
        vm.set_str(source_root.get(vm), "\0state", state_root.get(vm), true)?;

        let win = vm.window_object()?;
        let rs_ctor = vm.get_str(win, "ReadableStream")?;
        let readable = vm.invoke(
            rs_ctor,
            Val::undef(),
            vec![source_root.get(vm)],
            rs_ctor,
            true,
        )?;
        let readable_root = vm.root_native(readable);

        let writable = vm.new_object()?;
        let writable_root = vm.root_native(writable);
        vm.set_str(writable_root.get(vm), "\0state", state_root.get(vm), true)?;
        vm.set_str(writable_root.get(vm), "locked", Val::bool(false), true)?;
        let get_writer = vm.get_str(cache_root.get(vm), KEY_TS_GET_WRITER)?;
        let close_fn = vm.get_str(cache_root.get(vm), KEY_TS_CLOSE)?;
        let abort_fn = vm.get_str(cache_root.get(vm), KEY_TS_ABORT)?;
        vm.set_str(writable_root.get(vm), "getWriter", get_writer, true)?;
        vm.set_str(writable_root.get(vm), "close", close_fn, true)?;
        vm.set_str(writable_root.get(vm), "abort", abort_fn, true)?;

        let proto = vm
            .get_str(
                cache_root.get(vm),
                if is_encoder {
                    KEY_TES_PROTO
                } else {
                    KEY_TDS_PROTO
                },
            )?
            .cell()
            .ok_or_else(|| host("missing Text*Stream prototype"))?;
        let cell = vm.alloc_with(|token| {
            let mut obj = JsCell::blank(KIND_ORDINARY);
            obj.set_proto(token.field(proto));
            obj
        })?;
        let inst = apply_new_target(vm, Val::from_cell(cell), new_target)?;
        let inst_root = vm.root_native(inst);
        let enc = vm.get_str(codec_root.get(vm), "encoding")?;
        vm.set_str(inst_root.get(vm), "encoding", enc, true)?;
        if !is_encoder {
            let fatal = vm.get_str(codec_root.get(vm), "fatal")?;
            let ignore_bom = vm.get_str(codec_root.get(vm), "ignoreBOM")?;
            vm.set_str(inst_root.get(vm), "fatal", fatal, true)?;
            vm.set_str(inst_root.get(vm), "ignoreBOM", ignore_bom, true)?;
        }
        vm.set_str(inst_root.get(vm), "readable", readable_root.get(vm), true)?;
        vm.set_str(inst_root.get(vm), "writable", writable_root.get(vm), true)?;
        Ok(inst_root.get(vm))
    })
}

fn text_stream_start<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    controller: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let state = vm.get_str(this, "\0state")?;
    vm.set_str(state, "controller", controller, true)?;
    Ok(Val::undef())
}

fn text_stream_get_writer<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let state = vm.get_str(this, "\0state")?;
    let locked_val = vm.get_str(state, "locked")?;
    if vm.to_boolean(locked_val)? {
        return Err(vm.type_error("WritableStream is locked"));
    }
    vm.with_native_roots(|vm| {
        let this_root = vm.root_native(this);
        let state_root = vm.root_native(state);
        vm.set_str(state_root.get(vm), "locked", Val::bool(true), true)?;
        vm.set_str(this_root.get(vm), "locked", Val::bool(true), true)?;
        let cache = vm.dom_cache_value()?;
        let cache_root = vm.root_native(cache);
        let writer = vm.new_object()?;
        let writer_root = vm.root_native(writer);
        vm.set_str(writer_root.get(vm), "\0state", state_root.get(vm), true)?;
        vm.set_str(writer_root.get(vm), "\0writable", this_root.get(vm), true)?;
        let ready = vm.new_async_promise()?;
        let ready_root = vm.root_cell(ready);
        vm.resolve_promise(ready_root.get(vm), Val::undef())?;
        vm.set_str(
            writer_root.get(vm),
            "ready",
            Val::from_cell(ready_root.get(vm)),
            true,
        )?;
        let closed = vm.new_async_promise()?;
        let closed_root = vm.root_cell(closed);
        vm.set_str(
            writer_root.get(vm),
            "closed",
            Val::from_cell(closed_root.get(vm)),
            true,
        )?;
        vm.set_str(
            state_root.get(vm),
            "closedPromise",
            Val::from_cell(closed_root.get(vm)),
            true,
        )?;

        for (name, key) in [
            ("write", KEY_TS_WRITE),
            ("close", KEY_TS_CLOSE),
            ("abort", KEY_TS_ABORT),
            ("releaseLock", KEY_TS_RELEASE),
        ] {
            let f = vm.get_str(cache_root.get(vm), key)?;
            vm.set_str(writer_root.get(vm), name, f, true)?;
        }
        Ok(writer_root.get(vm))
    })
}

fn text_stream_writer_write<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    chunk: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    vm.with_native_roots(|vm| {
        let chunk_root = vm.root_native(chunk);
        let state = vm.get_str(this, "\0state")?;
        let state_root = vm.root_native(state);
        let codec = vm.get_str(state_root.get(vm), "codec")?;
        let codec_root = vm.root_native(codec);
        let ctrl = vm.get_str(state_root.get(vm), "controller")?;
        let ctrl_root = vm.root_native(ctrl);
        let is_enc_val = vm.get_str(state_root.get(vm), "isEncoder")?;
        let is_encoder = vm.to_boolean(is_enc_val)?;

        let out = if is_encoder {
            let enc_fn = vm.get_str(codec_root.get(vm), "encode")?;
            vm.call_value(
                enc_fn,
                codec_root.get(vm),
                &[chunk_root.get(vm)],
                CallMode::Call,
            )?
        } else {
            let opts = vm.new_object()?;
            let opts_root = vm.root_native(opts);
            vm.set_str(opts_root.get(vm), "stream", Val::bool(true), true)?;
            let dec_fn = vm.get_str(codec_root.get(vm), "decode")?;
            vm.call_value(
                dec_fn,
                codec_root.get(vm),
                &[chunk_root.get(vm), opts_root.get(vm)],
                CallMode::Call,
            )?
        };
        let out_root = vm.root_native(out);
        let enq_fn = vm.get_str(ctrl_root.get(vm), "enqueue")?;
        vm.call_value(
            enq_fn,
            ctrl_root.get(vm),
            &[out_root.get(vm)],
            CallMode::Call,
        )?;
        let p = vm.new_async_promise()?;
        let p_root = vm.root_cell(p);
        vm.resolve_promise(p_root.get(vm), Val::undef())?;
        Ok(Val::from_cell(p_root.get(vm)))
    })
}

fn text_stream_writer_close<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    vm.with_native_roots(|vm| {
        let state = vm.get_str(this, "\0state")?;
        let state_root = vm.root_native(state);
        let is_enc_val = vm.get_str(state_root.get(vm), "isEncoder")?;
        let is_encoder = vm.to_boolean(is_enc_val)?;
        let ctrl = vm.get_str(state_root.get(vm), "controller")?;
        let ctrl_root = vm.root_native(ctrl);
        if !is_encoder {
            let codec = vm.get_str(state_root.get(vm), "codec")?;
            let codec_root = vm.root_native(codec);
            let dec_fn = vm.get_str(codec_root.get(vm), "decode")?;
            let trailing = vm.call_value(dec_fn, codec_root.get(vm), &[], CallMode::Call)?;
            let trailing_root = vm.root_native(trailing);
            if !vm.to_string(trailing_root.get(vm))?.is_empty() {
                let enq_fn = vm.get_str(ctrl_root.get(vm), "enqueue")?;
                vm.call_value(
                    enq_fn,
                    ctrl_root.get(vm),
                    &[trailing_root.get(vm)],
                    CallMode::Call,
                )?;
            }
        }
        let close_fn = vm.get_str(ctrl_root.get(vm), "close")?;
        let _ = vm.call_value(close_fn, ctrl_root.get(vm), &[], CallMode::Call);
        if let Some(cp) = vm.get_str(state_root.get(vm), "closedPromise")?.cell() {
            vm.resolve_promise(cp, Val::undef())?;
        }
        let p = vm.new_async_promise()?;
        let p_root = vm.root_cell(p);
        vm.resolve_promise(p_root.get(vm), Val::undef())?;
        Ok(Val::from_cell(p_root.get(vm)))
    })
}

fn text_stream_writer_abort<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    reason: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    vm.with_native_roots(|vm| {
        let reason_root = vm.root_native(reason);
        let state = vm.get_str(this, "\0state")?;
        let state_root = vm.root_native(state);
        let ctrl = vm.get_str(state_root.get(vm), "controller")?;
        let ctrl_root = vm.root_native(ctrl);
        let err_fn = vm.get_str(ctrl_root.get(vm), "error")?;
        let _ = vm.call_value(
            err_fn,
            ctrl_root.get(vm),
            &[reason_root.get(vm)],
            CallMode::Call,
        );
        let p = vm.new_async_promise()?;
        let p_root = vm.root_cell(p);
        vm.resolve_promise(p_root.get(vm), Val::undef())?;
        Ok(Val::from_cell(p_root.get(vm)))
    })
}

fn text_stream_writer_release<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let state = vm.get_str(this, "\0state")?;
    let writable = vm.get_str(this, "\0writable")?;
    vm.set_str(state, "locked", Val::bool(false), true)?;
    if !vm.is_undefined(writable) {
        vm.set_str(writable, "locked", Val::bool(false), true)?;
    }
    Ok(Val::undef())
}
