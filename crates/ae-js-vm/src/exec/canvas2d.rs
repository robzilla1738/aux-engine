//! `HTMLCanvasElement`, `CanvasRenderingContext2D`, and `ImageData`.
//!
//! Spec: WHATWG HTML, the `canvas` element and `2d` context (`srgb` and
//! `display-p3` backing stores), plus W3C CSS Color Level 4 §13.2 perceptual
//! Oklch gamut mapping for out-of-gamut CSS colors painted into 8-bit buffers.

use ae_css::color::{PredefinedColorSpace, convert_pixel_color_space};
use ae_css::{Rgba, parse_color};
use ae_gc::{Gc, GcError, GcScope};

use super::exec_run::fail_gc;
use super::{Fail, Interp, PKey, Val, host};
use crate::buffer::EL_UINT8_CLAMPED;
use crate::cell::{
    JsCell, KIND_CANVAS_CONTEXT, KIND_CANVAS_GRADIENT, KIND_CANVAS_PATTERN, KIND_DOM_NODE,
    KIND_IMAGE_BITMAP, KIND_OFFSCREEN_CANVAS, KIND_TEXT_METRICS, KIND_TYPED_ARRAY,
};
use crate::native::{
    DOM_CACHE_ROOT, Method, N_CANVAS_CLEAR_RECT, N_CANVAS_CREATE_IMAGE_DATA, N_CANVAS_FILL_RECT,
    N_CANVAS_FILL_STYLE, N_CANVAS_FILL_STYLE_SET, N_CANVAS_GET_CONTEXT,
    N_CANVAS_GET_CONTEXT_ATTRIBUTES, N_CANVAS_GET_IMAGE_DATA, N_CANVAS_HEIGHT, N_CANVAS_HEIGHT_SET,
    N_CANVAS_PUT_IMAGE_DATA, N_CANVAS_WIDTH, N_CANVAS_WIDTH_SET, N_IMAGE_DATA_CTOR,
    apply_new_target, def_brand, def_constructible_interface, def_dom_accessor, def_dom_attribute,
    def_gc, def_interface, install_enumerable, ordinary, set_proto,
};
use crate::{
    CanvasBlend, CanvasDrawImage, CanvasFill, CanvasLineCap, CanvasLineJoin, CanvasPathOp,
    CanvasPathPaint, CanvasPut, CanvasStroke, value,
};

/// Cache key of `CanvasRenderingContext2D.prototype` on the DOM handle cache.
pub(crate) const CONTEXT_PROTO_KEY: &str = "canvas.2d.proto";
/// Cache key of `ImageData.prototype` on the DOM handle cache.
pub(crate) const IMAGE_DATA_PROTO_KEY: &str = "canvas.imagedata.proto";
/// Cache key of `Path2D.prototype` on the DOM handle cache.
pub(crate) const PATH2D_PROTO_KEY: &str = "canvas.path2d.proto";
/// Cache key of `TextMetrics.prototype` on the DOM handle cache.
pub(crate) const TEXT_METRICS_PROTO_KEY: &str = "canvas.textmetrics.proto";
/// Cache key of `CanvasGradient.prototype` on the DOM handle cache.
pub(crate) const GRADIENT_PROTO_KEY: &str = "canvas.gradient.proto";
/// Cache key of `CanvasPattern.prototype` on the DOM handle cache.
pub(crate) const PATTERN_PROTO_KEY: &str = "canvas.pattern.proto";
/// Cache key of `OffscreenCanvas.prototype` on the DOM handle cache.
pub(crate) const OFFSCREEN_CANVAS_PROTO_KEY: &str = "canvas.offscreen.proto";
/// Cache key of `OffscreenCanvasRenderingContext2D.prototype`.
pub(crate) const OFFSCREEN_CONTEXT_PROTO_KEY: &str = "canvas.offscreen.context.proto";
/// Cache key of `ImageBitmap.prototype` on the DOM handle cache.
pub(crate) const IMAGE_BITMAP_PROTO_KEY: &str = "canvas.imagebitmap.proto";
/// Cache key of `ImageBitmapRenderingContext.prototype`.
pub(crate) const BITMAP_RENDERER_PROTO_KEY: &str = "canvas.bitmaprenderer.proto";

/// High-bit namespace separating `Path2D` keys from DOM element handles in `canvas2d`.
const PATH2D_KEY_FLAG: u64 = 1u64 << 63;
/// Hidden property on a `Path2D` JS object storing its numeric table id.
const PATH2D_ID_PROP: &str = "\0path2dId";

/// HTML namespace URI. Same string as [`super::dom::HTML_NAMESPACE_URI`].
const HTML_NAMESPACE: &str = "http://www.w3.org/1999/xhtml";

/// Default canvas bitmap width. WHATWG HTML, the `canvas` element.
const DEFAULT_WIDTH: u32 = 300;
/// Default canvas bitmap height. WHATWG HTML, the `canvas` element.
const DEFAULT_HEIGHT: u32 = 150;

/// Initial `fillStyle`. The canvas spec's default is opaque black.
const DEFAULT_FILL: &str = "#000000";

/// Stored on `cell.primitive_id` for `KIND_CANVAS_CONTEXT`: `0` = `"srgb"`, `1` = `"display-p3"`.
const SPACE_SRGB: u32 = 0;
const SPACE_DISPLAY_P3: u32 = 1;
/// Offscreen context bit in `KIND_CANVAS_CONTEXT::primitive_id` (the `canvas`
/// getter wraps the offscreen owner instead of the hidden canvas element).
const OFFSCREEN_CONTEXT_FLAG: u32 = 1 << 1;
/// Bitmap-renderer context bit in `KIND_CANVAS_CONTEXT::primitive_id`.
const BITMAP_RENDERER_FLAG: u32 = 1 << 2;
/// Cache-value keys for the 2D context-to-hidden-canvas state.
const KEY_FILL_STYLE_OBJECT: &str = "\0fillStyleObject";
const KEY_STROKE_STYLE_OBJECT: &str = "\0strokeStyleObject";
const KEY_GRADIENT_TYPE: &str = "\0gradientType";
const KEY_GRADIENT_STOPS: &str = "\0gradientStops";
const KEY_PATTERN_TRANSFORM: &str = "\0patternTransform";

/// Largest bitmap edge this host will allocate.
const MAX_IMAGE_DATA_EDGE: u64 = 4096;
/// Largest `ImageData` allocation in bytes.
const MAX_IMAGE_DATA_BYTES: u64 = 16 * 1024 * 1024;

pub(crate) const N_CANVAS_EXT_BASE: u32 = 2610;
pub(crate) const N_CANVAS_CANVAS: u32 = 2610;
pub(crate) const N_CANVAS_STROKE_STYLE: u32 = 2611;
pub(crate) const N_CANVAS_STROKE_STYLE_SET: u32 = 2612;
pub(crate) const N_CANVAS_LINE_WIDTH: u32 = 2613;
pub(crate) const N_CANVAS_LINE_WIDTH_SET: u32 = 2614;
pub(crate) const N_CANVAS_LINE_CAP: u32 = 2615;
pub(crate) const N_CANVAS_LINE_CAP_SET: u32 = 2616;
pub(crate) const N_CANVAS_LINE_JOIN: u32 = 2617;
pub(crate) const N_CANVAS_LINE_JOIN_SET: u32 = 2618;
pub(crate) const N_CANVAS_MITER_LIMIT: u32 = 2619;
pub(crate) const N_CANVAS_MITER_LIMIT_SET: u32 = 2620;
pub(crate) const N_CANVAS_GLOBAL_ALPHA: u32 = 2621;
pub(crate) const N_CANVAS_GLOBAL_ALPHA_SET: u32 = 2622;
pub(crate) const N_CANVAS_COMPOSITE_OP: u32 = 2623;
pub(crate) const N_CANVAS_COMPOSITE_OP_SET: u32 = 2624;
pub(crate) const N_CANVAS_SHADOW_BLUR: u32 = 2625;
pub(crate) const N_CANVAS_SHADOW_BLUR_SET: u32 = 2626;
pub(crate) const N_CANVAS_SHADOW_COLOR: u32 = 2627;
pub(crate) const N_CANVAS_SHADOW_COLOR_SET: u32 = 2628;
pub(crate) const N_CANVAS_SHADOW_OFFSET_X: u32 = 2629;
pub(crate) const N_CANVAS_SHADOW_OFFSET_X_SET: u32 = 2630;
pub(crate) const N_CANVAS_SHADOW_OFFSET_Y: u32 = 2631;
pub(crate) const N_CANVAS_SHADOW_OFFSET_Y_SET: u32 = 2632;
pub(crate) const N_CANVAS_LINE_DASH_OFFSET: u32 = 2633;
pub(crate) const N_CANVAS_LINE_DASH_OFFSET_SET: u32 = 2634;
pub(crate) const N_CANVAS_FONT: u32 = 2635;
pub(crate) const N_CANVAS_FONT_SET: u32 = 2636;
pub(crate) const N_CANVAS_SAVE: u32 = 2637;
pub(crate) const N_CANVAS_RESTORE: u32 = 2638;
pub(crate) const N_CANVAS_RESET: u32 = 2639;
pub(crate) const N_CANVAS_SCALE: u32 = 2640;
pub(crate) const N_CANVAS_ROTATE: u32 = 2641;
pub(crate) const N_CANVAS_TRANSLATE: u32 = 2642;
pub(crate) const N_CANVAS_TRANSFORM: u32 = 2643;
pub(crate) const N_CANVAS_SET_TRANSFORM: u32 = 2644;
pub(crate) const N_CANVAS_RESET_TRANSFORM: u32 = 2645;
pub(crate) const N_CANVAS_GET_TRANSFORM: u32 = 2646;
pub(crate) const N_CANVAS_BEGIN_PATH: u32 = 2647;
pub(crate) const N_CANVAS_CLOSE_PATH: u32 = 2648;
pub(crate) const N_CANVAS_MOVE_TO: u32 = 2649;
pub(crate) const N_CANVAS_LINE_TO: u32 = 2650;
pub(crate) const N_CANVAS_QUAD_TO: u32 = 2651;
pub(crate) const N_CANVAS_BEZIER_TO: u32 = 2652;
pub(crate) const N_CANVAS_ARC: u32 = 2653;
pub(crate) const N_CANVAS_ARC_TO: u32 = 2654;
pub(crate) const N_CANVAS_ELLIPSE: u32 = 2655;
pub(crate) const N_CANVAS_RECT: u32 = 2656;
pub(crate) const N_CANVAS_ROUND_RECT: u32 = 2657;
pub(crate) const N_CANVAS_FILL: u32 = 2658;
pub(crate) const N_CANVAS_STROKE: u32 = 2659;
pub(crate) const N_CANVAS_STROKE_RECT: u32 = 2660;
pub(crate) const N_CANVAS_CLIP: u32 = 2661;
pub(crate) const N_CANVAS_DRAW_IMAGE: u32 = 2662;
pub(crate) const N_CANVAS_SET_LINE_DASH: u32 = 2663;
pub(crate) const N_CANVAS_GET_LINE_DASH: u32 = 2664;
pub(crate) const N_CANVAS_FILL_TEXT: u32 = 2665;
pub(crate) const N_CANVAS_STROKE_TEXT: u32 = 2666;
pub(crate) const N_CANVAS_MEASURE_TEXT: u32 = 2667;
pub(crate) const N_PATH2D_CTOR: u32 = 2668;
pub(crate) const N_PATH2D_ADD_PATH: u32 = 2669;
pub(crate) const N_CANVAS_EXT_LAST: u32 = N_PATH2D_ADD_PATH;

const _: () = assert!(N_CANVAS_EXT_LAST < crate::native::N_RAF_REQUEST);

#[derive(Debug, Clone)]
struct CanvasSaved {
    transform: [f64; 6],
    fill_style: String,
    stroke_style: String,
    line_width: f64,
    line_cap: CanvasLineCap,
    line_join: CanvasLineJoin,
    miter_limit: f64,
    global_alpha: f64,
    blend: CanvasBlend,
    shadow_blur: f64,
    shadow_color: String,
    shadow_offset_x: f64,
    shadow_offset_y: f64,
    line_dash: Vec<f64>,
    line_dash_offset: f64,
    font: String,
    image_smoothing_enabled: bool,
    image_smoothing_quality: String,
    filter: String,
    lang: String,
    text_align: String,
    text_baseline: String,
    direction: String,
    letter_spacing: String,
    font_kerning: String,
    font_stretch: String,
    font_variant_caps: String,
    text_rendering: String,
    word_spacing: String,
}

impl Default for CanvasSaved {
    fn default() -> Self {
        Self {
            transform: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
            fill_style: DEFAULT_FILL.to_owned(),
            stroke_style: DEFAULT_FILL.to_owned(),
            line_width: 1.0,
            line_cap: CanvasLineCap::Butt,
            line_join: CanvasLineJoin::Miter,
            miter_limit: 10.0,
            global_alpha: 1.0,
            blend: CanvasBlend::SourceOver,
            shadow_blur: 0.0,
            shadow_color: "rgba(0, 0, 0, 0)".to_owned(),
            shadow_offset_x: 0.0,
            shadow_offset_y: 0.0,
            line_dash: Vec::new(),
            line_dash_offset: 0.0,
            font: "10px sans-serif".to_owned(),
            image_smoothing_enabled: true,
            image_smoothing_quality: "low".to_owned(),
            filter: "none".to_owned(),
            lang: "inherit".to_owned(),
            text_align: "start".to_owned(),
            text_baseline: "alphabetic".to_owned(),
            direction: "inherit".to_owned(),
            letter_spacing: "0px".to_owned(),
            font_kerning: "auto".to_owned(),
            font_stretch: "normal".to_owned(),
            font_variant_caps: "normal".to_owned(),
            text_rendering: "auto".to_owned(),
            word_spacing: "0px".to_owned(),
        }
    }
}

/// Persistent per-context Canvas 2D state kept on [`crate::Realm`].
#[derive(Debug, Clone, Default)]
pub(crate) struct Canvas2dState {
    current: CanvasSaved,
    stack: Vec<CanvasSaved>,
    path: Vec<CanvasPathOp>,
    last_point: Option<[f64; 2]>,
    subpath_start: Option<[f64; 2]>,
}

pub(crate) const N_CANVAS_IS_CONTEXT_LOST: u32 = 5400;
pub(crate) const N_CANVAS_IMAGE_SMOOTHING_ENABLED: u32 = 5401;
pub(crate) const N_CANVAS_IMAGE_SMOOTHING_ENABLED_SET: u32 = 5402;
pub(crate) const N_CANVAS_IMAGE_SMOOTHING_QUALITY: u32 = 5403;
pub(crate) const N_CANVAS_IMAGE_SMOOTHING_QUALITY_SET: u32 = 5404;
pub(crate) const N_CANVAS_CREATE_LINEAR_GRADIENT: u32 = 5405;
pub(crate) const N_CANVAS_CREATE_RADIAL_GRADIENT: u32 = 5406;
pub(crate) const N_CANVAS_CREATE_CONIC_GRADIENT: u32 = 5407;
pub(crate) const N_CANVAS_CREATE_PATTERN: u32 = 5408;
pub(crate) const N_CANVAS_FILTER: u32 = 5409;
pub(crate) const N_CANVAS_FILTER_SET: u32 = 5410;
pub(crate) const N_CANVAS_IS_POINT_IN_PATH: u32 = 5411;
pub(crate) const N_CANVAS_IS_POINT_IN_STROKE: u32 = 5412;
pub(crate) const N_CANVAS_DRAW_FOCUS_IF_NEEDED: u32 = 5413;
pub(crate) const N_CANVAS_LANG: u32 = 5414;
pub(crate) const N_CANVAS_LANG_SET: u32 = 5415;
pub(crate) const N_CANVAS_TEXT_ALIGN: u32 = 5416;
pub(crate) const N_CANVAS_TEXT_ALIGN_SET: u32 = 5417;
pub(crate) const N_CANVAS_TEXT_BASELINE: u32 = 5418;
pub(crate) const N_CANVAS_TEXT_BASELINE_SET: u32 = 5419;
pub(crate) const N_CANVAS_DIRECTION: u32 = 5420;
pub(crate) const N_CANVAS_DIRECTION_SET: u32 = 5421;
pub(crate) const N_CANVAS_LETTER_SPACING: u32 = 5422;
pub(crate) const N_CANVAS_LETTER_SPACING_SET: u32 = 5423;
pub(crate) const N_CANVAS_FONT_KERNING: u32 = 5424;
pub(crate) const N_CANVAS_FONT_KERNING_SET: u32 = 5425;
pub(crate) const N_CANVAS_FONT_STRETCH: u32 = 5426;
pub(crate) const N_CANVAS_FONT_STRETCH_SET: u32 = 5427;
pub(crate) const N_CANVAS_FONT_VARIANT_CAPS: u32 = 5428;
pub(crate) const N_CANVAS_FONT_VARIANT_CAPS_SET: u32 = 5429;
pub(crate) const N_CANVAS_TEXT_RENDERING: u32 = 5430;
pub(crate) const N_CANVAS_TEXT_RENDERING_SET: u32 = 5431;
pub(crate) const N_CANVAS_WORD_SPACING: u32 = 5432;
pub(crate) const N_CANVAS_WORD_SPACING_SET: u32 = 5433;
pub(crate) const N_CANVAS_GRADIENT_ADD_COLOR_STOP: u32 = 5434;
pub(crate) const N_CANVAS_PATTERN_SET_TRANSFORM: u32 = 5435;
pub(crate) const N_TEXT_METRICS_WIDTH: u32 = 5436;
pub(crate) const N_TEXT_METRICS_ACTUAL_LEFT: u32 = 5437;
pub(crate) const N_TEXT_METRICS_ACTUAL_RIGHT: u32 = 5438;
pub(crate) const N_TEXT_METRICS_FONT_ASCENT: u32 = 5439;
pub(crate) const N_TEXT_METRICS_FONT_DESCENT: u32 = 5440;
pub(crate) const N_TEXT_METRICS_ACTUAL_ASCENT: u32 = 5441;
pub(crate) const N_TEXT_METRICS_ACTUAL_DESCENT: u32 = 5442;
pub(crate) const N_TEXT_METRICS_EM_ASCENT: u32 = 5443;
pub(crate) const N_TEXT_METRICS_EM_DESCENT: u32 = 5444;
pub(crate) const N_TEXT_METRICS_HANGING: u32 = 5445;
pub(crate) const N_TEXT_METRICS_ALPHABETIC: u32 = 5446;
pub(crate) const N_TEXT_METRICS_IDEOGRAPHIC: u32 = 5447;
pub(crate) const N_IMAGE_DATA_WIDTH: u32 = 5448;
pub(crate) const N_IMAGE_DATA_HEIGHT: u32 = 5449;
pub(crate) const N_IMAGE_DATA_DATA: u32 = 5450;
pub(crate) const N_IMAGE_DATA_PIXEL_FORMAT: u32 = 5451;
pub(crate) const N_IMAGE_DATA_COLOR_SPACE: u32 = 5452;
pub(crate) const N_OFFSCREEN_CANVAS_CTOR: u32 = 5453;
pub(crate) const N_OFFSCREEN_WIDTH: u32 = 5454;
pub(crate) const N_OFFSCREEN_WIDTH_SET: u32 = 5455;
pub(crate) const N_OFFSCREEN_HEIGHT: u32 = 5456;
pub(crate) const N_OFFSCREEN_HEIGHT_SET: u32 = 5457;
pub(crate) const N_OFFSCREEN_GET_CONTEXT: u32 = 5458;
pub(crate) const N_OFFSCREEN_TRANSFER_TO_BITMAP: u32 = 5459;
pub(crate) const N_OFFSCREEN_CONVERT_TO_BLOB: u32 = 5460;
pub(crate) const N_OFFSCREEN_ON_CONTEXT_LOST: u32 = 5461;
pub(crate) const N_OFFSCREEN_ON_CONTEXT_LOST_SET: u32 = 5462;
pub(crate) const N_OFFSCREEN_ON_CONTEXT_RESTORED: u32 = 5463;
pub(crate) const N_OFFSCREEN_ON_CONTEXT_RESTORED_SET: u32 = 5464;
pub(crate) const N_IMAGE_BITMAP_WIDTH: u32 = 5465;
pub(crate) const N_IMAGE_BITMAP_HEIGHT: u32 = 5466;
pub(crate) const N_IMAGE_BITMAP_CLOSE: u32 = 5467;
pub(crate) const N_IBR_CANVAS: u32 = 5468;
pub(crate) const N_IBR_TRANSFER_FROM_IMAGE_BITMAP: u32 = 5469;
pub(crate) const N_CANVAS_TO_DATA_URL: u32 = 5470;
pub(crate) const N_CANVAS_TO_BLOB: u32 = 5471;
pub(crate) const N_CANVAS_TRANSFER_CONTROL: u32 = 5472;

/// Whether `id` is a canvas or `ImageData` native.
pub(crate) fn owns(id: u32) -> bool {
    (N_CANVAS_GET_CONTEXT..=N_IMAGE_DATA_CTOR).contains(&id)
        || (N_CANVAS_EXT_BASE..=N_CANVAS_EXT_LAST).contains(&id)
        || (N_CANVAS_IS_CONTEXT_LOST..=N_CANVAS_TRANSFER_CONTROL).contains(&id)
}

/// Dispatches canvas natives.
pub(crate) fn call<'gc>(
    vm: &mut Interp<'gc>,
    id: u32,
    this: Val<'gc>,
    args: &[Val<'gc>],
    new_target: Val<'gc>,
    construct: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    let arg_at = |index: usize| args.get(index).copied().unwrap_or_else(Val::undef);
    if (N_CANVAS_IS_CONTEXT_LOST..=N_CANVAS_TRANSFER_CONTROL).contains(&id) {
        return call_extra(vm, id, this, args, new_target, construct);
    }
    match id {
        N_CANVAS_GET_CONTEXT => vm.canvas_get_context(this, args),
        N_CANVAS_WIDTH => vm.canvas_dimension(this, "width", DEFAULT_WIDTH),
        N_CANVAS_WIDTH_SET => vm.canvas_set_dimension(this, "width", arg_at(0)),
        N_CANVAS_HEIGHT => vm.canvas_dimension(this, "height", DEFAULT_HEIGHT),
        N_CANVAS_HEIGHT_SET => vm.canvas_set_dimension(this, "height", arg_at(0)),
        N_CANVAS_FILL_STYLE => vm.canvas_fill_style(this),
        N_CANVAS_FILL_STYLE_SET => vm.canvas_set_fill_style(this, arg_at(0)),
        N_CANVAS_FILL_RECT => vm.canvas_paint_rect(this, args, false),
        N_CANVAS_CLEAR_RECT => vm.canvas_paint_rect(this, args, true),
        N_CANVAS_GET_CONTEXT_ATTRIBUTES => vm.canvas_get_context_attributes(this),
        N_CANVAS_GET_IMAGE_DATA => vm.canvas_get_image_data(this, args),
        N_CANVAS_CREATE_IMAGE_DATA => vm.canvas_create_image_data(this, args),
        N_CANVAS_PUT_IMAGE_DATA => vm.canvas_put_image_data(this, args),
        N_IMAGE_DATA_CTOR => vm.image_data_constructor(args, new_target, construct),
        N_CANVAS_CANVAS => {
            let cell = vm.context_cell(this)?;
            let element = vm.context_element(cell)?;
            if vm.context_is_offscreen(cell)? {
                vm.offscreen_wrapper_for_element(element)
            } else {
                vm.dom_wrap(element)
            }
        }
        N_CANVAS_STROKE_STYLE => vm.canvas_stroke_style(this),
        N_CANVAS_STROKE_STYLE_SET => vm.canvas_set_stroke_style(this, arg_at(0)),
        N_CANVAS_LINE_WIDTH => {
            let el = vm.ctx_element_checked(this)?;
            Ok(Val::number(vm.c2d_state(el).current.line_width))
        }
        N_CANVAS_LINE_WIDTH_SET => vm.canvas_set_line_width(this, arg_at(0)),
        N_CANVAS_LINE_CAP => {
            let el = vm.ctx_element_checked(this)?;
            let s = match vm.c2d_state(el).current.line_cap {
                CanvasLineCap::Butt => "butt",
                CanvasLineCap::Round => "round",
                CanvasLineCap::Square => "square",
            };
            vm.new_string(s)
        }
        N_CANVAS_LINE_CAP_SET => vm.canvas_set_line_cap(this, arg_at(0)),
        N_CANVAS_LINE_JOIN => {
            let el = vm.ctx_element_checked(this)?;
            let s = match vm.c2d_state(el).current.line_join {
                CanvasLineJoin::Miter => "miter",
                CanvasLineJoin::Round => "round",
                CanvasLineJoin::Bevel => "bevel",
            };
            vm.new_string(s)
        }
        N_CANVAS_LINE_JOIN_SET => vm.canvas_set_line_join(this, arg_at(0)),
        N_CANVAS_MITER_LIMIT => {
            let el = vm.ctx_element_checked(this)?;
            Ok(Val::number(vm.c2d_state(el).current.miter_limit))
        }
        N_CANVAS_MITER_LIMIT_SET => vm.canvas_set_positive_f64(this, arg_at(0), |s, v| {
            s.current.miter_limit = v;
        }),
        N_CANVAS_GLOBAL_ALPHA => {
            let el = vm.ctx_element_checked(this)?;
            Ok(Val::number(vm.c2d_state(el).current.global_alpha))
        }
        N_CANVAS_GLOBAL_ALPHA_SET => vm.canvas_set_global_alpha(this, arg_at(0)),
        N_CANVAS_COMPOSITE_OP => {
            let el = vm.ctx_element_checked(this)?;
            let s = match vm.c2d_state(el).current.blend {
                CanvasBlend::SourceOver => "source-over",
                CanvasBlend::Lighter => "lighter",
                CanvasBlend::Copy => "copy",
                CanvasBlend::DestinationOver => "destination-over",
                CanvasBlend::SourceAtop => "source-atop",
                CanvasBlend::DestinationOut => "destination-out",
            };
            vm.new_string(s)
        }
        N_CANVAS_COMPOSITE_OP_SET => vm.canvas_set_composite_op(this, arg_at(0)),
        N_CANVAS_SHADOW_BLUR => {
            let el = vm.ctx_element_checked(this)?;
            Ok(Val::number(vm.c2d_state(el).current.shadow_blur))
        }
        N_CANVAS_SHADOW_BLUR_SET => vm.canvas_set_nonneg_f64(this, arg_at(0), |s, v| {
            s.current.shadow_blur = v;
        }),
        N_CANVAS_SHADOW_COLOR => {
            let el = vm.ctx_element_checked(this)?;
            let c = vm.c2d_state(el).current.shadow_color.clone();
            vm.new_string(&c)
        }
        N_CANVAS_SHADOW_COLOR_SET => vm.canvas_set_shadow_color(this, arg_at(0)),
        N_CANVAS_SHADOW_OFFSET_X => {
            let el = vm.ctx_element_checked(this)?;
            Ok(Val::number(vm.c2d_state(el).current.shadow_offset_x))
        }
        N_CANVAS_SHADOW_OFFSET_X_SET => vm.canvas_set_finite_f64(this, arg_at(0), |s, v| {
            s.current.shadow_offset_x = v;
        }),
        N_CANVAS_SHADOW_OFFSET_Y => {
            let el = vm.ctx_element_checked(this)?;
            Ok(Val::number(vm.c2d_state(el).current.shadow_offset_y))
        }
        N_CANVAS_SHADOW_OFFSET_Y_SET => vm.canvas_set_finite_f64(this, arg_at(0), |s, v| {
            s.current.shadow_offset_y = v;
        }),
        N_CANVAS_LINE_DASH_OFFSET => {
            let el = vm.ctx_element_checked(this)?;
            Ok(Val::number(vm.c2d_state(el).current.line_dash_offset))
        }
        N_CANVAS_LINE_DASH_OFFSET_SET => vm.canvas_set_finite_f64(this, arg_at(0), |s, v| {
            s.current.line_dash_offset = v;
        }),
        N_CANVAS_FONT => {
            let el = vm.ctx_element_checked(this)?;
            let f = vm.c2d_state(el).current.font.clone();
            vm.new_string(&f)
        }
        N_CANVAS_FONT_SET => {
            let el = vm.ctx_element_checked(this)?;
            let text = vm.to_string(arg_at(0))?;
            vm.c2d_state(el).current.font = text;
            Ok(Val::undef())
        }
        N_CANVAS_SAVE => vm.canvas_save(this),
        N_CANVAS_RESTORE => vm.canvas_restore(this),
        N_CANVAS_RESET => vm.canvas_reset(this),
        N_CANVAS_SCALE => vm.canvas_scale(this, args),
        N_CANVAS_ROTATE => vm.canvas_rotate(this, args),
        N_CANVAS_TRANSLATE => vm.canvas_translate(this, args),
        N_CANVAS_TRANSFORM => vm.canvas_transform(this, args),
        N_CANVAS_SET_TRANSFORM => vm.canvas_set_transform(this, args),
        N_CANVAS_RESET_TRANSFORM => {
            let el = vm.ctx_element_checked(this)?;
            vm.c2d_state(el).current.transform = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
            Ok(Val::undef())
        }
        N_CANVAS_GET_TRANSFORM => vm.canvas_get_transform(this),
        N_CANVAS_BEGIN_PATH => {
            let el = vm.ctx_element_checked(this)?;
            let state = vm.c2d_state(el);
            state.path.clear();
            state.last_point = None;
            state.subpath_start = None;
            Ok(Val::undef())
        }
        N_CANVAS_CLOSE_PATH => {
            let el = vm.path_target_key(this)?;
            let state = vm.c2d_state(el);
            if let Some(start) = state.subpath_start {
                state.path.push(CanvasPathOp::Close);
                state.last_point = Some(start);
            }
            Ok(Val::undef())
        }
        N_CANVAS_MOVE_TO => vm.canvas_move_to(this, args),
        N_CANVAS_LINE_TO => vm.canvas_line_to(this, args),
        N_CANVAS_QUAD_TO => vm.canvas_quad_to(this, args),
        N_CANVAS_BEZIER_TO => vm.canvas_bezier_to(this, args),
        N_CANVAS_ARC => vm.canvas_arc(this, args),
        N_CANVAS_ARC_TO => vm.canvas_arc_to(this, args),
        N_CANVAS_ELLIPSE => vm.canvas_ellipse(this, args),
        N_CANVAS_RECT => vm.canvas_rect(this, args),
        N_CANVAS_ROUND_RECT => vm.canvas_round_rect(this, args),
        N_CANVAS_FILL => vm.canvas_fill_path_op(this, args),
        N_CANVAS_STROKE => vm.canvas_stroke_path_op(this, args),
        N_CANVAS_STROKE_RECT => vm.canvas_stroke_rect(this, args),
        N_CANVAS_CLIP => {
            let _ = vm.context_cell(this)?;
            Ok(Val::undef())
        }
        N_CANVAS_DRAW_IMAGE => vm.canvas_draw_image_op(this, args),
        N_CANVAS_SET_LINE_DASH => vm.canvas_set_line_dash(this, arg_at(0)),
        N_CANVAS_GET_LINE_DASH => vm.canvas_get_line_dash(this),
        N_CANVAS_FILL_TEXT | N_CANVAS_STROKE_TEXT => {
            let _ = vm.context_cell(this)?;
            Ok(Val::undef())
        }
        N_CANVAS_MEASURE_TEXT => vm.canvas_measure_text(this, args),
        N_PATH2D_CTOR => vm.path2d_constructor(args, new_target, construct),
        N_PATH2D_ADD_PATH => vm.path2d_add_path(this, args),
        _ => Err(host(format!("unknown canvas native {id}"))),
    }
}

impl<'gc> Interp<'gc> {
    fn canvas_get_context(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if args.is_empty() {
            return Err(self.type_error("getContext requires a context type"));
        }
        let element = self.canvas_element(this)?;
        let context_type = self.to_string(arg(args, 0))?;
        if !matches!(context_type.as_str(), "2d" | "bitmaprenderer") {
            return Ok(Val::null());
        }
        let cache = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_CACHE_ROOT)
            .map_err(fail_gc)?;
        let cache_val = Val::from_cell(cache);
        let transferred = self.get_str(cache_val, &format!("canvasTransferred{element}"))?;
        if !self.is_undefined(transferred) && self.to_boolean(transferred)? {
            return Err(self.dom_exception(
                "InvalidStateError",
                "the canvas control has been transferred to an OffscreenCanvas",
            ));
        }
        let mode_key = format!("cmode{element}");
        let existing_mode = self.get_str(cache_val, &mode_key)?;
        if !self.is_undefined(existing_mode) {
            let existing = self.to_string(existing_mode)?;
            if existing != context_type {
                return Ok(Val::null());
            }
        }
        let cache_key = format!("c{context_type}{element}");
        let cached = self.get_str(cache_val, &cache_key)?;
        if !self.is_undefined(cached) {
            return Ok(cached);
        }
        if context_type == "bitmaprenderer" {
            let proto = self.canvas_proto(BITMAP_RENDERER_PROTO_KEY)?;
            let cell = self.alloc_with(|token| {
                let mut cell = JsCell::blank(KIND_CANVAS_CONTEXT);
                cell.proto = token.field(proto);
                cell.primitive_id = BITMAP_RENDERER_FLAG;
                cell.text = element.to_string();
                cell
            })?;
            let value = Val::from_cell(cell);
            let mode_val = self.new_string("bitmaprenderer")?;
            self.def_val(
                cache,
                &PKey::Str(mode_key.into()),
                mode_val,
                true,
                false,
                true,
            )?;
            self.def_val(
                cache,
                &PKey::Str(cache_key.into()),
                value,
                true,
                false,
                true,
            )?;
            return Ok(value);
        }
        let requested_p3 = self.parse_color_space_settings(args.get(1).copied(), false)?;
        let proto = self.canvas_proto(CONTEXT_PROTO_KEY)?;
        let space_id = if requested_p3 {
            SPACE_DISPLAY_P3
        } else {
            SPACE_SRGB
        };
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_CANVAS_CONTEXT);
            cell.proto = token.field(proto);
            cell.primitive_id = space_id;
            cell.text = element.to_string();
            DEFAULT_FILL.clone_into(&mut cell.name);
            cell
        })?;
        let value = Val::from_cell(cell);
        let mode_val = self.new_string("2d")?;
        self.def_val(
            cache,
            &PKey::Str(mode_key.into()),
            mode_val,
            true,
            false,
            true,
        )?;
        self.def_val(
            cache,
            &PKey::Str(cache_key.into()),
            value,
            true,
            false,
            true,
        )?;
        Ok(value)
    }

    fn canvas_get_context_attributes(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.context_cell(this)?;
        let display_p3 = self.context_is_display_p3(cell)?;
        let attrs = self.new_object()?;
        let Some(attrs_cell) = attrs.cell else {
            return Ok(attrs);
        };
        let space_val = self.new_string(color_space_str(display_p3))?;
        self.def_val(
            attrs_cell,
            &PKey::Str("alpha".into()),
            Val::bool(true),
            true,
            true,
            true,
        )?;
        self.def_val(
            attrs_cell,
            &PKey::Str("colorSpace".into()),
            space_val,
            true,
            true,
            true,
        )?;
        self.def_val(
            attrs_cell,
            &PKey::Str("desynchronized".into()),
            Val::bool(false),
            true,
            true,
            true,
        )?;
        self.def_val(
            attrs_cell,
            &PKey::Str("willReadFrequently".into()),
            Val::bool(false),
            true,
            true,
            true,
        )?;
        Ok(attrs)
    }

    fn canvas_dimension(
        &mut self,
        this: Val<'gc>,
        name: &str,
        default: u32,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.canvas_element(this)?;
        let raw = self.dom_host_call(|host| host.get_attribute(element, name))?;
        let length = reflected_unsigned(raw.as_deref(), default);
        Ok(Val::number(f64::from(length)))
    }

    fn canvas_set_dimension(
        &mut self,
        this: Val<'gc>,
        name: &str,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.canvas_element(this)?;
        let length = value::to_uint32(self.to_number(value)?);
        self.dom_host_call(|host| host.set_attribute(element, name, &length.to_string()))?;
        self.dom_host_call(|host| host.canvas_clear(element))?;
        self.reset_fill_style(element)?;
        Ok(Val::undef())
    }

    fn canvas_fill_style(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.context_cell(this)?;
        let object = self.get_str(Val::from_cell(cell), KEY_FILL_STYLE_OBJECT)?;
        if !self.is_undefined(object) && !self.is_null(object) {
            return Ok(object);
        }
        let element = self.context_element(cell)?;
        if let Some(state) = self.canvas2d.get(&element) {
            let style = state.current.fill_style.clone();
            return self.new_string(&style);
        }
        let style = self.scope.get(cell).map_err(fail_gc)?.name.clone();
        self.new_string(&style)
    }

    fn canvas_set_fill_style(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.context_cell(this)?;
        if self.is_object(value)? {
            if self.is_canvas_style_object(value)? {
                self.def_val(
                    cell,
                    &PKey::Str(KEY_FILL_STYLE_OBJECT.into()),
                    value,
                    true,
                    false,
                    true,
                )?;
                return Ok(Val::undef());
            }
            // Web IDL union string conversion would stringify an arbitrary
            // object; an object is only assignable when it is a gradient or
            // pattern in the canvas style union.
            if self.is_object(value)? {
                return Err(
                    self.type_error("fillStyle must be a string, CanvasGradient, or CanvasPattern")
                );
            }
            return Ok(Val::undef());
        }
        let style = self.to_string(value)?;
        // WHATWG HTML Canvas 2D: an unparsable CSS color string leaves the
        // previous fillStyle unchanged.
        if parse_color(&style).is_err() {
            return Ok(Val::undef());
        }
        self.def_val(
            cell,
            &PKey::Str(KEY_FILL_STYLE_OBJECT.into()),
            Val::undef(),
            true,
            false,
            true,
        )?;
        let element = self.context_element(cell)?;
        self.c2d_state(element)
            .current
            .fill_style
            .clone_from(&style);
        self.scope
            .mutate_cell(cell, |cell, _| cell.name = style)
            .map_err(fail_gc)?;
        Ok(Val::undef())
    }

    fn canvas_paint_rect(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
        clear: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if args.len() < 4 {
            let fn_name = if clear { "clearRect" } else { "fillRect" };
            return Err(self.type_error(&format!("{fn_name} requires 4 arguments")));
        }
        let cell = self.context_cell(this)?;
        let x = self.to_number(arg(args, 0))?;
        let y = self.to_number(arg(args, 1))?;
        let w = self.to_number(arg(args, 2))?;
        let h = self.to_number(arg(args, 3))?;
        if ![x, y, w, h].iter().all(|value| value.is_finite()) {
            return Ok(Val::undef());
        }
        let display_p3 = self.context_is_display_p3(cell)?;
        let fallback_style = self.scope.get(cell).map_err(fail_gc)?.name.clone();
        let element = self.context_element(cell)?;
        let bitmap_width = self.bitmap_axis(element, "width", DEFAULT_WIDTH)?;
        let bitmap_height = self.bitmap_axis(element, "height", DEFAULT_HEIGHT)?;
        let (transform, style, alpha, blend) = {
            let st = self.c2d_state(element);
            if st.current.fill_style == DEFAULT_FILL && fallback_style != DEFAULT_FILL {
                st.current.fill_style = fallback_style;
            }
            (
                st.current.transform,
                st.current.fill_style.clone(),
                st.current.global_alpha,
                st.current.blend,
            )
        };
        let identity = transform == [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
        if identity
            && (alpha - 1.0).abs() <= f64::EPSILON
            && (clear || blend == CanvasBlend::SourceOver)
        {
            let color = if clear {
                [0, 0, 0, 0]
            } else {
                resolve_fill(&style, display_p3)
            };
            self.dom_host_call(|host| {
                host.canvas_fill_rect(
                    element,
                    CanvasFill {
                        bitmap_width,
                        bitmap_height,
                        display_p3,
                        x,
                        y,
                        width: w,
                        height: h,
                        color,
                    },
                )
            })?;
            return Ok(Val::undef());
        }
        let color = if clear {
            [0, 0, 0, 0]
        } else {
            resolve_fill(&style, display_p3)
        };
        let eff_blend = if clear { CanvasBlend::Copy } else { blend };
        let eff_alpha = if clear { 1.0 } else { alpha };
        let corners = [
            transform_pt(transform, x, y),
            transform_pt(transform, x + w, y),
            transform_pt(transform, x + w, y + h),
            transform_pt(transform, x, y + h),
        ];
        let commands = [
            CanvasPathOp::MoveTo {
                x: corners[0][0],
                y: corners[0][1],
            },
            CanvasPathOp::LineTo {
                x: corners[1][0],
                y: corners[1][1],
            },
            CanvasPathOp::LineTo {
                x: corners[2][0],
                y: corners[2][1],
            },
            CanvasPathOp::LineTo {
                x: corners[3][0],
                y: corners[3][1],
            },
            CanvasPathOp::Close,
        ];
        self.dom_host_call(|host| {
            host.canvas_fill_path(
                element,
                &CanvasPathPaint {
                    bitmap_width,
                    bitmap_height,
                    display_p3,
                    commands: &commands,
                    color,
                    alpha: eff_alpha,
                    blend: eff_blend,
                    even_odd: false,
                },
            )
        })?;
        Ok(Val::undef())
    }

    fn canvas_get_image_data(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if args.len() < 4 {
            return Err(self.type_error("getImageData requires at least 4 arguments"));
        }
        let cell = self.context_cell(this)?;
        let context_p3 = self.context_is_display_p3(cell)?;
        let mut sx = self.enforce_range_i64(arg(args, 0))?;
        let mut sy = self.enforce_range_i64(arg(args, 1))?;
        let raw_sw = self.enforce_range_i64(arg(args, 2))?;
        let raw_sh = self.enforce_range_i64(arg(args, 3))?;
        let target_p3 = self.parse_color_space_settings(args.get(4).copied(), context_p3)?;
        if raw_sw == 0 || raw_sh == 0 {
            return Err(self.dom_exception(
                "IndexSizeError",
                "getImageData width and height must be non-zero",
            ));
        }
        let sw_i64 = if raw_sw < 0 {
            sx = sx.saturating_add(raw_sw);
            raw_sw.saturating_neg()
        } else {
            raw_sw
        };
        let sh_i64 = if raw_sh < 0 {
            sy = sy.saturating_add(raw_sh);
            raw_sh.saturating_neg()
        } else {
            raw_sh
        };
        let (Ok(sw), Ok(sh)) = (u32::try_from(sw_i64), u32::try_from(sh_i64)) else {
            return Err(
                self.dom_exception("IndexSizeError", "getImageData dimensions out of range")
            );
        };
        let element = self.context_element(cell)?;
        let bitmap_width = self.bitmap_axis(element, "width", DEFAULT_WIDTH)?;
        let bitmap_height = self.bitmap_axis(element, "height", DEFAULT_HEIGHT)?;
        let (stored_space, mut rgba) = self.dom_host_call(|host| {
            host.canvas_read_pixels(element, bitmap_width, bitmap_height, sx, sy, sw, sh)
        })?;
        let src_p3 = stored_space.unwrap_or(context_p3);
        if src_p3 != target_p3 {
            let from = predefined_space(src_p3);
            let to = predefined_space(target_p3);
            for px in rgba.as_chunks_mut::<4>().0 {
                if px[3] == 0 && px[0] == 0 && px[1] == 0 && px[2] == 0 {
                    continue;
                }
                let mapped = convert_pixel_color_space([px[0], px[1], px[2], px[3]], from, to);
                px.copy_from_slice(&mapped);
            }
        }
        self.build_image_data_object(sw, sh, target_p3, rgba, Val::undef())
    }

    fn canvas_create_image_data(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if args.is_empty() {
            return Err(self.type_error("createImageData requires at least 1 argument"));
        }
        let cell = self.context_cell(this)?;
        let context_p3 = self.context_is_display_p3(cell)?;
        if args.len() == 1 {
            let first = arg(args, 0);
            if !self.is_object(first)? {
                return Err(self.type_error("createImageData requires an ImageData or (sw, sh)"));
            }
            let w_val = self.get_str(first, "width")?;
            let h_val = self.get_str(first, "height")?;
            let cs_val = self.get_str(first, "colorSpace")?;
            let sw = self.nonzero_image_edge(w_val)?;
            let sh = self.nonzero_image_edge(h_val)?;
            let p3 = if self.is_undefined(cs_val) {
                context_p3
            } else {
                self.to_string(cs_val)? == "display-p3"
            };
            let len = checked_image_bytes(sw, sh).ok_or_else(|| {
                self.dom_exception("IndexSizeError", "ImageData dimensions too large")
            })?;
            return self.build_image_data_object(sw, sh, p3, vec![0u8; len], Val::undef());
        }
        let raw_sw = self.enforce_range_i64(arg(args, 0))?;
        let raw_sh = self.enforce_range_i64(arg(args, 1))?;
        let target_p3 = self.parse_color_space_settings(args.get(2).copied(), context_p3)?;
        if raw_sw == 0 || raw_sh == 0 {
            return Err(self.dom_exception(
                "IndexSizeError",
                "createImageData width and height must be non-zero",
            ));
        }
        let (Ok(sw), Ok(sh)) = (
            u32::try_from(raw_sw.unsigned_abs()),
            u32::try_from(raw_sh.unsigned_abs()),
        ) else {
            return Err(self.dom_exception("IndexSizeError", "ImageData dimensions out of range"));
        };
        let len = checked_image_bytes(sw, sh).ok_or_else(|| {
            self.dom_exception("IndexSizeError", "ImageData dimensions too large")
        })?;
        self.build_image_data_object(sw, sh, target_p3, vec![0u8; len], Val::undef())
    }

    fn canvas_put_image_data(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if args.len() < 3 {
            return Err(self.type_error("putImageData requires at least 3 arguments"));
        }
        let cell = self.context_cell(this)?;
        let context_p3 = self.context_is_display_p3(cell)?;
        let img = arg(args, 0);
        if !self.is_object(img)? {
            return Err(self.type_error("putImageData argument 1 must be an ImageData object"));
        }
        let dx = self.enforce_range_i64(arg(args, 1))?;
        let dy = self.enforce_range_i64(arg(args, 2))?;
        let w_val = self.get_str(img, "width")?;
        let h_val = self.get_str(img, "height")?;
        let sw = self.nonzero_image_edge(w_val)?;
        let sh = self.nonzero_image_edge(h_val)?;
        let cs_val = self.get_str(img, "colorSpace")?;
        let src_p3 = if self.is_undefined(cs_val) {
            false
        } else {
            self.to_string(cs_val)? == "display-p3"
        };
        let data_val = self.get_str(img, "data")?;
        let expected_len = checked_image_bytes(sw, sh).ok_or_else(|| {
            self.dom_exception("IndexSizeError", "ImageData dimensions too large")
        })?;
        let mut rgba = Vec::with_capacity(expected_len);
        for idx in 0..expected_len {
            let v = self.get_str(data_val, &idx.to_string())?;
            let n = self.to_number(v)?;
            let clamped = if !n.is_finite() || n <= 0.0 {
                0u8
            } else if n >= 255.0 {
                255u8
            } else {
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                let b = n.round() as u8;
                b
            };
            rgba.push(clamped);
        }
        if src_p3 != context_p3 {
            let from = predefined_space(src_p3);
            let to = predefined_space(context_p3);
            for px in rgba.as_chunks_mut::<4>().0 {
                let mapped = convert_pixel_color_space([px[0], px[1], px[2], px[3]], from, to);
                px.copy_from_slice(&mapped);
            }
        }
        let element = self.context_element(cell)?;
        let bitmap_width = self.bitmap_axis(element, "width", DEFAULT_WIDTH)?;
        let bitmap_height = self.bitmap_axis(element, "height", DEFAULT_HEIGHT)?;
        self.dom_host_call(|host| {
            host.canvas_put_pixels(
                element,
                CanvasPut {
                    bitmap_width,
                    bitmap_height,
                    display_p3: context_p3,
                    dx,
                    dy,
                    width: sw,
                    height: sh,
                    rgba: &rgba,
                },
            )
        })?;
        Ok(Val::undef())
    }

    fn image_data_constructor(
        &mut self,
        args: &[Val<'gc>],
        new_target: Val<'gc>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !construct {
            return Err(
                self.type_error("Failed to construct 'ImageData': Please use the 'new' operator")
            );
        }
        if args.len() < 2 {
            return Err(self.type_error("ImageData constructor requires at least 2 arguments"));
        }
        let first = arg(args, 0);
        // Overload 1: `new ImageData(Uint8ClampedArray, sw [, sh [, settings]])`.
        if let Some(first_cell) = first.cell
            && self.kind(first_cell)? == KIND_TYPED_ARRAY
            && self.scope.get(first_cell).map_err(fail_gc)?.primitive_id == EL_UINT8_CLAMPED
        {
            let sw = self.nonzero_image_edge(arg(args, 1))?;
            let data_len = usize::try_from(
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                {
                    self.scope.get(first_cell).map_err(fail_gc)?.length as u64
                },
            )
            .unwrap_or(0);
            if data_len == 0 || data_len % 4 != 0 {
                return Err(self.dom_exception(
                    "InvalidStateError",
                    "ImageData data length is not a non-zero multiple of 4",
                ));
            }
            let total_pixels = data_len / 4;
            let sw_usize = usize::try_from(sw).unwrap_or(1);
            if total_pixels % sw_usize != 0 {
                return Err(self.dom_exception(
                    "IndexSizeError",
                    "ImageData data length is not a multiple of (4 * width)",
                ));
            }
            let computed_sh = u32::try_from(total_pixels / sw_usize).map_err(|_| {
                self.dom_exception("IndexSizeError", "ImageData height out of range")
            })?;
            let sh = if let Some(&sh_arg) = args.get(2)
                && !self.is_undefined(sh_arg)
            {
                let explicit = self.nonzero_image_edge(sh_arg)?;
                if explicit != computed_sh {
                    return Err(self.dom_exception(
                        "IndexSizeError",
                        "ImageData explicit height does not match data length",
                    ));
                }
                explicit
            } else {
                computed_sh
            };
            let display_p3 = self.parse_color_space_settings(args.get(3).copied(), false)?;
            return self.wrap_existing_image_data(sw, sh, display_p3, first, new_target);
        }

        // Overload 2: `new ImageData(sw, sh [, settings])`.
        let sw = self.nonzero_image_edge(first)?;
        let sh = self.nonzero_image_edge(arg(args, 1))?;
        let display_p3 = self.parse_color_space_settings(args.get(2).copied(), false)?;
        let len = checked_image_bytes(sw, sh).ok_or_else(|| {
            self.dom_exception("IndexSizeError", "ImageData dimensions too large")
        })?;
        self.build_image_data_object(sw, sh, display_p3, vec![0u8; len], new_target)
    }

    fn build_image_data_object(
        &mut self,
        width: u32,
        height: u32,
        display_p3: bool,
        rgba: Vec<u8>,
        new_target: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let len = u64::try_from(rgba.len())
            .map_err(|_| self.range_error("ImageData buffer length overflow"))?;
        self.with_native_roots(|vm| {
            let new_target_root = vm.root_native(new_target);
            let buffer = vm.alloc_buffer(len, None, Some(rgba))?;
            let buffer_root = vm.root_cell(buffer);
            #[allow(clippy::cast_precision_loss)]
            let data = vm.make_typed(
                EL_UINT8_CLAMPED,
                buffer_root.get(vm),
                0,
                len as f64,
                Val::undef(),
            )?;
            vm.wrap_existing_image_data(width, height, display_p3, data, new_target_root.get(vm))
        })
    }

    fn wrap_existing_image_data(
        &mut self,
        width: u32,
        height: u32,
        display_p3: bool,
        data: Val<'gc>,
        new_target: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.with_native_roots(|vm| {
            let data_root = vm.root_native(data);
            let new_target_root = vm.root_native(new_target);
            let cache = vm
                .scope
                .handle_from_named_root::<JsCell>(DOM_CACHE_ROOT)
                .map_err(fail_gc)?;
            let proto = vm.get_str(Val::from_cell(cache), IMAGE_DATA_PROTO_KEY)?;
            let proto_root = vm.root_native(proto);
            let obj = vm.new_object()?;
            let obj_root = vm.root_native(obj);
            let cs = vm.new_string(color_space_str(display_p3))?;
            let obj_val = obj_root.get(vm);
            if let (Some(obj_cell), Some(proto_cell)) = (obj_val.cell, proto_root.get(vm).cell) {
                vm.scope
                    .write_field(obj_cell, |c| &c.proto, Some(proto_cell))
                    .map_err(fail_gc)?;
                vm.def_val(
                    obj_cell,
                    &PKey::Str("data".into()),
                    data_root.get(vm),
                    false,
                    true,
                    false,
                )?;
                vm.def_val(
                    obj_cell,
                    &PKey::Str("width".into()),
                    Val::number(f64::from(width)),
                    false,
                    true,
                    true,
                )?;
                vm.def_val(
                    obj_cell,
                    &PKey::Str("height".into()),
                    Val::number(f64::from(height)),
                    false,
                    true,
                    true,
                )?;
                vm.def_val(
                    obj_cell,
                    &PKey::Str("colorSpace".into()),
                    cs,
                    false,
                    true,
                    true,
                )?;
                let pf = vm.new_string("rgba-unorm8")?;
                vm.def_val(
                    obj_cell,
                    &PKey::Str("pixelFormat".into()),
                    pf,
                    false,
                    true,
                    true,
                )?;
            }
            apply_new_target(vm, obj_root.get(vm), new_target_root.get(vm))
        })
    }

    /// Parses a WebIDL `CanvasRenderingContext2DSettings` or `ImageDataSettings`
    /// dictionary (`{ colorSpace?: PredefinedColorSpace }`), returning `true` for
    /// `"display-p3"` and `false` for `"srgb"`.
    fn parse_color_space_settings(
        &mut self,
        raw: Option<Val<'gc>>,
        default_display_p3: bool,
    ) -> Result<bool, Fail<'gc>> {
        let Some(val) = raw else {
            return Ok(default_display_p3);
        };
        if self.is_undefined(val) || self.is_null(val) {
            return Ok(default_display_p3);
        }
        if !self.is_object(val)? {
            return Err(self.type_error("settings argument must be an object"));
        }
        let cs = self.get_str(val, "colorSpace")?;
        if self.is_undefined(cs) {
            return Ok(default_display_p3);
        }
        let text = self.to_string(cs)?;
        match text.as_str() {
            "srgb" => Ok(false),
            "display-p3" => Ok(true),
            _ => Err(self.type_error(&format!(
                "Invalid PredefinedColorSpace '{text}': expected 'srgb' or 'display-p3'"
            ))),
        }
    }

    fn enforce_range_i64(&mut self, value: Val<'gc>) -> Result<i64, Fail<'gc>> {
        let n = self.to_number(value)?;
        if !n.is_finite() {
            return Err(self.type_error("The provided value is non-finite"));
        }
        let t = n.trunc();
        if !(-2_147_483_648.0..=2_147_483_647.0).contains(&t) {
            return Err(self.type_error("Value is outside the 'long' range"));
        }
        #[allow(clippy::cast_possible_truncation)]
        Ok(t as i64)
    }

    fn nonzero_image_edge(&mut self, value: Val<'gc>) -> Result<u32, Fail<'gc>> {
        let n = self.to_number(value)?;
        if !n.is_finite() {
            return Err(self.type_error("ImageData dimension must be finite"));
        }
        let t = n.trunc();
        if t < 0.0 || t > 4_294_967_295.0 {
            return Err(self.type_error("ImageData dimension is outside 'unsigned long' range"));
        }
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let edge = t as u32;
        if edge == 0 {
            return Err(self.dom_exception("IndexSizeError", "ImageData dimension cannot be zero"));
        }
        Ok(edge)
    }

    fn canvas_element(&mut self, this: Val<'gc>) -> Result<u64, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        let name = self.dom_host_call(|host| host.local_name(element))?;
        let namespace = self.dom_host_call(|host| host.namespace_uri(element))?;
        if name != "canvas" || namespace.as_deref() != Some(HTML_NAMESPACE) {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(element)
    }

    fn context_cell(&mut self, this: Val<'gc>) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.kind(cell)? != KIND_CANVAS_CONTEXT {
            return Err(self.type_error("Illegal invocation"));
        }
        let primitive_id = self.scope.get(cell).map_err(fail_gc)?.primitive_id;
        if primitive_id & BITMAP_RENDERER_FLAG != 0 {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(cell)
    }

    fn context_is_display_p3(&self, cell: Gc<'gc, JsCell>) -> Result<bool, Fail<'gc>> {
        Ok(self.scope.get(cell).map_err(fail_gc)?.primitive_id & 1 == SPACE_DISPLAY_P3)
    }

    fn context_is_offscreen(&self, cell: Gc<'gc, JsCell>) -> Result<bool, Fail<'gc>> {
        Ok(self.scope.get(cell).map_err(fail_gc)?.primitive_id & OFFSCREEN_CONTEXT_FLAG != 0)
    }

    fn context_element(&mut self, cell: Gc<'gc, JsCell>) -> Result<u64, Fail<'gc>> {
        let text = self.scope.get(cell).map_err(fail_gc)?.text.clone();
        text.parse::<u64>()
            .map_err(|_| host("canvas context holds a corrupt element handle"))
    }

    fn bitmap_axis(&mut self, element: u64, name: &str, default: u32) -> Result<u32, Fail<'gc>> {
        let raw = self.dom_host_call(|host| host.get_attribute(element, name))?;
        Ok(reflected_unsigned(raw.as_deref(), default))
    }

    fn reset_fill_style(&mut self, element: u64) -> Result<(), Fail<'gc>> {
        self.canvas2d.remove(&element);
        let cache = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_CACHE_ROOT)
            .map_err(fail_gc)?;
        let cached = self.get_str(Val::from_cell(cache), &format!("c2d{element}"))?;
        let Some(cell) = cached.cell else {
            return Ok(());
        };
        if self.kind(cell)? != KIND_CANVAS_CONTEXT {
            return Ok(());
        }
        self.scope
            .mutate_cell(cell, |cell, _| DEFAULT_FILL.clone_into(&mut cell.name))
            .map_err(fail_gc)?;
        Ok(())
    }

    fn ctx_element_checked(&mut self, this: Val<'gc>) -> Result<u64, Fail<'gc>> {
        let cell = self.context_cell(this)?;
        self.context_element(cell)
    }

    fn path2d_key(&self, value: Val<'gc>) -> Result<Option<u64>, Fail<'gc>> {
        let Some(cell) = value.cell else {
            return Ok(None);
        };
        let obj = self.scope.get(cell).map_err(fail_gc)?;
        let Some(prop) = obj.props.iter().find(|p| {
            !p.accessor && matches!(&p.key, crate::cell::Key::Str(k) if k == PATH2D_ID_PROP)
        }) else {
            return Ok(None);
        };
        if !prop.value.edge.is_null() {
            return Ok(None);
        }
        let Some(num) = crate::value::as_f64(prop.value.imm) else {
            return Ok(None);
        };
        if !num.is_finite() || num < 1.0 {
            return Ok(None);
        }
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let id = num as u64;
        Ok(Some(PATH2D_KEY_FLAG | id))
    }

    fn path_target_key(&mut self, this: Val<'gc>) -> Result<u64, Fail<'gc>> {
        if let Some(key) = self.path2d_key(this)? {
            return Ok(key);
        }
        self.ctx_element_checked(this)
    }

    fn next_path2d_id(&self) -> u64 {
        let last = self
            .canvas2d
            .keys()
            .rev()
            .find(|&&k| (k & PATH2D_KEY_FLAG) != 0)
            .map_or(0, |&k| k & !PATH2D_KEY_FLAG);
        last.saturating_add(1)
    }

    /// Spec: WHATWG HTML §4.12.5.1.12 (`Path2D` constructor).
    fn path2d_constructor(
        &mut self,
        args: &[Val<'gc>],
        new_target: Val<'gc>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !construct {
            return Err(self.type_error("Path2D constructor requires 'new'"));
        }
        self.with_native_roots(|vm| {
            let new_target = vm.root_native(new_target);
            let first_root = args.first().copied().map(|v| vm.root_native(v));
            let mut state = Canvas2dState::default();
            if let Some(first_root) = first_root {
                let first = first_root.get(vm);
                if !vm.is_undefined(first) {
                    if let Some(src_key) = vm.path2d_key(first)? {
                        if let Some(src) = vm.canvas2d.get(&src_key) {
                            state.path.clone_from(&src.path);
                            state.last_point = src.last_point;
                            state.subpath_start = src.subpath_start;
                        }
                    } else {
                        let d = vm.to_string(first_root.get(vm))?;
                        parse_svg_path_data(&d, &mut state);
                    }
                }
            }
            let id = vm.next_path2d_id();
            vm.canvas2d.insert(PATH2D_KEY_FLAG | id, state);
            let cache = vm
                .scope
                .handle_from_named_root::<JsCell>(DOM_CACHE_ROOT)
                .map_err(fail_gc)?;
            let proto = vm.get_str(Val::from_cell(cache), PATH2D_PROTO_KEY)?;
            let proto = vm.root_native(proto);
            let obj = vm.new_object()?;
            let obj = vm.root_native(obj);
            if let Some(cell) = obj.get(vm).cell {
                if let Some(proto_cell) = proto.get(vm).cell {
                    vm.scope
                        .write_field(cell, |c| &c.proto, Some(proto_cell))
                        .map_err(fail_gc)?;
                }
                #[allow(clippy::cast_precision_loss)]
                let id_val = Val::number(id as f64);
                vm.def_val(
                    cell,
                    &PKey::Str(PATH2D_ID_PROP.into()),
                    id_val,
                    false,
                    false,
                    false,
                )?;
            }
            apply_new_target(vm, obj.get(vm), new_target.get(vm))
        })
    }

    /// Spec: WHATWG HTML §4.12.5.1.12 (`Path2D.prototype.addPath`).
    fn path2d_add_path(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.with_native_roots(|vm| {
            let src_root = vm.root_native(arg(args, 0));
            let mat_root = args.get(1).copied().map(|v| vm.root_native(v));
            let Some(dst_key) = vm.path2d_key(this)? else {
                return Err(vm.type_error("Illegal invocation"));
            };
            let Some(src_key) = vm.path2d_key(src_root.get(vm))? else {
                return Err(vm.type_error("addPath requires a Path2D argument"));
            };
            let mut ctm = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
            if let Some(mat_root) = mat_root {
                let mat = mat_root.get(vm);
                if !vm.is_undefined(mat) && !vm.is_null(mat) {
                    ctm = [
                        vm.num_field_or(mat_root.get(vm), "a", 1.0)?,
                        vm.num_field_or(mat_root.get(vm), "b", 0.0)?,
                        vm.num_field_or(mat_root.get(vm), "c", 0.0)?,
                        vm.num_field_or(mat_root.get(vm), "d", 1.0)?,
                        vm.num_field_or(mat_root.get(vm), "e", 0.0)?,
                        vm.num_field_or(mat_root.get(vm), "f", 0.0)?,
                    ];
                    if !ctm.iter().all(|v| v.is_finite()) {
                        return Ok(Val::undef());
                    }
                }
            }
            let ops = vm
                .canvas2d
                .get(&src_key)
                .map(|s| transform_path_ops(&s.path, ctm))
                .unwrap_or_default();
            if !ops.is_empty() {
                vm.c2d_state(dst_key).path.extend(ops);
            }
            Ok(Val::undef())
        })
    }

    fn c2d_state(&mut self, element: u64) -> &mut Canvas2dState {
        self.canvas2d.entry(element).or_default()
    }

    fn canvas_stroke_style(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.context_cell(this)?;
        let object = self.get_str(Val::from_cell(cell), KEY_STROKE_STYLE_OBJECT)?;
        if !self.is_undefined(object) && !self.is_null(object) {
            return Ok(object);
        }
        let element = self.context_element(cell)?;
        let s = self.c2d_state(element).current.stroke_style.clone();
        self.new_string(&s)
    }

    fn canvas_set_stroke_style(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.context_cell(this)?;
        let element = self.context_element(cell)?;
        if self.is_object(value)? {
            if self.is_canvas_style_object(value)? {
                self.def_val(
                    cell,
                    &PKey::Str(KEY_STROKE_STYLE_OBJECT.into()),
                    value,
                    true,
                    false,
                    true,
                )?;
                return Ok(Val::undef());
            }
            return Err(
                self.type_error("strokeStyle must be a string, CanvasGradient, or CanvasPattern")
            );
        }
        let style = self.to_string(value)?;
        if parse_color(&style).is_err() {
            return Ok(Val::undef());
        }
        self.def_val(
            cell,
            &PKey::Str(KEY_STROKE_STYLE_OBJECT.into()),
            Val::undef(),
            true,
            false,
            true,
        )?;
        self.c2d_state(element).current.stroke_style = style;
        Ok(Val::undef())
    }

    fn canvas_set_line_width(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.ctx_element_checked(this)?;
        let v = self.to_number(value)?;
        if v.is_finite() && v > 0.0 {
            self.c2d_state(element).current.line_width = v;
        }
        Ok(Val::undef())
    }

    fn canvas_set_positive_f64(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
        apply: fn(&mut Canvas2dState, f64),
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.ctx_element_checked(this)?;
        let v = self.to_number(value)?;
        if v.is_finite() && v > 0.0 {
            apply(self.c2d_state(element), v);
        }
        Ok(Val::undef())
    }

    fn canvas_set_nonneg_f64(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
        apply: fn(&mut Canvas2dState, f64),
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.ctx_element_checked(this)?;
        let v = self.to_number(value)?;
        if v.is_finite() && v >= 0.0 {
            apply(self.c2d_state(element), v);
        }
        Ok(Val::undef())
    }

    fn canvas_set_finite_f64(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
        apply: fn(&mut Canvas2dState, f64),
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.ctx_element_checked(this)?;
        let v = self.to_number(value)?;
        if v.is_finite() {
            apply(self.c2d_state(element), v);
        }
        Ok(Val::undef())
    }

    fn canvas_set_line_cap(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.ctx_element_checked(this)?;
        let s = self.to_string(value)?;
        let cap = match s.as_str() {
            "butt" => CanvasLineCap::Butt,
            "round" => CanvasLineCap::Round,
            "square" => CanvasLineCap::Square,
            _ => return Ok(Val::undef()),
        };
        self.c2d_state(element).current.line_cap = cap;
        Ok(Val::undef())
    }

    fn canvas_set_line_join(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.ctx_element_checked(this)?;
        let s = self.to_string(value)?;
        let join = match s.as_str() {
            "miter" => CanvasLineJoin::Miter,
            "round" => CanvasLineJoin::Round,
            "bevel" => CanvasLineJoin::Bevel,
            _ => return Ok(Val::undef()),
        };
        self.c2d_state(element).current.line_join = join;
        Ok(Val::undef())
    }

    fn canvas_set_global_alpha(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.ctx_element_checked(this)?;
        let v = self.to_number(value)?;
        if v.is_finite() && (0.0..=1.0).contains(&v) {
            self.c2d_state(element).current.global_alpha = v;
        }
        Ok(Val::undef())
    }

    fn canvas_set_composite_op(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.ctx_element_checked(this)?;
        let s = self.to_string(value)?;
        let blend = match s.as_str() {
            "source-over" => CanvasBlend::SourceOver,
            "lighter" => CanvasBlend::Lighter,
            "copy" => CanvasBlend::Copy,
            "destination-over" => CanvasBlend::DestinationOver,
            "source-atop" => CanvasBlend::SourceAtop,
            "destination-out" => CanvasBlend::DestinationOut,
            _ => return Ok(Val::undef()),
        };
        self.c2d_state(element).current.blend = blend;
        Ok(Val::undef())
    }

    fn canvas_set_shadow_color(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.ctx_element_checked(this)?;
        let style = self.to_string(value)?;
        if parse_color(&style).is_ok() {
            self.c2d_state(element).current.shadow_color = style;
        }
        Ok(Val::undef())
    }

    fn canvas_save(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.context_cell(this)?;
        let element = self.context_element(cell)?;
        let fill_cell_name = self.scope.get(cell).map_err(fail_gc)?.name.clone();
        let st = self.c2d_state(element);
        if st.current.fill_style == DEFAULT_FILL && fill_cell_name != DEFAULT_FILL {
            st.current.fill_style = fill_cell_name;
        }
        let snapshot = st.current.clone();
        st.stack.push(snapshot);
        Ok(Val::undef())
    }

    fn canvas_restore(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.context_cell(this)?;
        let element = self.context_element(cell)?;
        let restored = self.c2d_state(element).stack.pop();
        if let Some(saved) = restored {
            let fill = saved.fill_style.clone();
            self.c2d_state(element).current = saved;
            self.scope
                .mutate_cell(cell, |c, _| c.name = fill)
                .map_err(fail_gc)?;
        }
        Ok(Val::undef())
    }

    fn canvas_reset(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.context_cell(this)?;
        let element = self.context_element(cell)?;
        let _ = self.dom_host_call(|host| host.canvas_clear(element));
        let _ = self.reset_fill_style(element);
        self.def_val(
            cell,
            &PKey::Str(KEY_FILL_STYLE_OBJECT.into()),
            Val::undef(),
            true,
            false,
            true,
        )?;
        self.def_val(
            cell,
            &PKey::Str(KEY_STROKE_STYLE_OBJECT.into()),
            Val::undef(),
            true,
            false,
            true,
        )?;
        Ok(Val::undef())
    }

    fn canvas_scale(&mut self, this: Val<'gc>, args: &[Val<'gc>]) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.ctx_element_checked(this)?;
        let sx = self.to_number(arg(args, 0))?;
        let sy = self.to_number(arg(args, 1))?;
        if sx.is_finite() && sy.is_finite() {
            let cur = &mut self.c2d_state(element).current.transform;
            *cur = mul_affine(*cur, [sx, 0.0, 0.0, sy, 0.0, 0.0]);
        }
        Ok(Val::undef())
    }

    fn canvas_rotate(&mut self, this: Val<'gc>, args: &[Val<'gc>]) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.ctx_element_checked(this)?;
        let angle = self.to_number(arg(args, 0))?;
        if angle.is_finite() {
            let (s, c) = angle.sin_cos();
            let cur = &mut self.c2d_state(element).current.transform;
            *cur = mul_affine(*cur, [c, s, -s, c, 0.0, 0.0]);
        }
        Ok(Val::undef())
    }

    fn canvas_translate(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.ctx_element_checked(this)?;
        let tx = self.to_number(arg(args, 0))?;
        let ty = self.to_number(arg(args, 1))?;
        if tx.is_finite() && ty.is_finite() {
            let cur = &mut self.c2d_state(element).current.transform;
            *cur = mul_affine(*cur, [1.0, 0.0, 0.0, 1.0, tx, ty]);
        }
        Ok(Val::undef())
    }

    fn canvas_transform(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.ctx_element_checked(this)?;
        let Some(m) = self.read_matrix_6(args)? else {
            return Ok(Val::undef());
        };
        let cur = &mut self.c2d_state(element).current.transform;
        *cur = mul_affine(*cur, m);
        Ok(Val::undef())
    }

    fn canvas_set_transform(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.ctx_element_checked(this)?;
        if args.is_empty() {
            self.c2d_state(element).current.transform = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
            return Ok(Val::undef());
        }
        if args.len() == 1 && self.is_object(arg(args, 0))? {
            let obj = arg(args, 0);
            let a = self.num_field_or(obj, "a", 1.0)?;
            let b = self.num_field_or(obj, "b", 0.0)?;
            let c = self.num_field_or(obj, "c", 0.0)?;
            let d = self.num_field_or(obj, "d", 1.0)?;
            let e = self.num_field_or(obj, "e", 0.0)?;
            let f = self.num_field_or(obj, "f", 0.0)?;
            if [a, b, c, d, e, f].iter().all(|v| v.is_finite()) {
                self.c2d_state(element).current.transform = [a, b, c, d, e, f];
            }
            return Ok(Val::undef());
        }
        if let Some(m) = self.read_matrix_6(args)? {
            self.c2d_state(element).current.transform = m;
        }
        Ok(Val::undef())
    }

    fn canvas_get_transform(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.ctx_element_checked(this)?;
        let [a, b, c, d, e, f] = self.c2d_state(element).current.transform;
        let obj = self.new_object()?;
        for (k, v) in [("a", a), ("b", b), ("c", c), ("d", d), ("e", e), ("f", f)] {
            self.create_data_str(obj, k, Val::number(v))?;
        }
        Ok(obj)
    }

    fn read_matrix_6(&mut self, args: &[Val<'gc>]) -> Result<Option<[f64; 6]>, Fail<'gc>> {
        if args.len() < 6 {
            return Err(self.type_error("transform requires 6 arguments"));
        }
        let m = [
            self.to_number(arg(args, 0))?,
            self.to_number(arg(args, 1))?,
            self.to_number(arg(args, 2))?,
            self.to_number(arg(args, 3))?,
            self.to_number(arg(args, 4))?,
            self.to_number(arg(args, 5))?,
        ];
        Ok(m.iter().all(|v| v.is_finite()).then_some(m))
    }

    fn num_field_or(&mut self, obj: Val<'gc>, name: &str, default: f64) -> Result<f64, Fail<'gc>> {
        let val = self.get_str(obj, name)?;
        if self.is_undefined(val) {
            Ok(default)
        } else {
            self.to_number(val)
        }
    }

    fn canvas_move_to(&mut self, this: Val<'gc>, args: &[Val<'gc>]) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.path_target_key(this)?;
        let x = self.to_number(arg(args, 0))?;
        let y = self.to_number(arg(args, 1))?;
        if x.is_finite() && y.is_finite() {
            let st = self.c2d_state(element);
            let pt = transform_pt(st.current.transform, x, y);
            st.path.push(CanvasPathOp::MoveTo { x: pt[0], y: pt[1] });
            st.last_point = Some(pt);
            st.subpath_start = Some(pt);
        }
        Ok(Val::undef())
    }

    fn canvas_line_to(&mut self, this: Val<'gc>, args: &[Val<'gc>]) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.path_target_key(this)?;
        let x = self.to_number(arg(args, 0))?;
        let y = self.to_number(arg(args, 1))?;
        if x.is_finite() && y.is_finite() {
            let st = self.c2d_state(element);
            let pt = transform_pt(st.current.transform, x, y);
            if st.path.is_empty() {
                st.path.push(CanvasPathOp::MoveTo { x: pt[0], y: pt[1] });
                st.subpath_start = Some(pt);
            } else {
                st.path.push(CanvasPathOp::LineTo { x: pt[0], y: pt[1] });
            }
            st.last_point = Some(pt);
        }
        Ok(Val::undef())
    }

    fn canvas_quad_to(&mut self, this: Val<'gc>, args: &[Val<'gc>]) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.path_target_key(this)?;
        let cpx = self.to_number(arg(args, 0))?;
        let cpy = self.to_number(arg(args, 1))?;
        let x = self.to_number(arg(args, 2))?;
        let y = self.to_number(arg(args, 3))?;
        if [cpx, cpy, x, y].iter().all(|v| v.is_finite()) {
            let st = self.c2d_state(element);
            let cp = transform_pt(st.current.transform, cpx, cpy);
            let pt = transform_pt(st.current.transform, x, y);
            if st.path.is_empty() {
                st.path.push(CanvasPathOp::MoveTo { x: cp[0], y: cp[1] });
                st.subpath_start = Some(cp);
            }
            st.path.push(CanvasPathOp::QuadTo {
                cx: cp[0],
                cy: cp[1],
                x: pt[0],
                y: pt[1],
            });
            st.last_point = Some(pt);
        }
        Ok(Val::undef())
    }

    fn canvas_bezier_to(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.path_target_key(this)?;
        let cp1x = self.to_number(arg(args, 0))?;
        let cp1y = self.to_number(arg(args, 1))?;
        let cp2x = self.to_number(arg(args, 2))?;
        let cp2y = self.to_number(arg(args, 3))?;
        let x = self.to_number(arg(args, 4))?;
        let y = self.to_number(arg(args, 5))?;
        if [cp1x, cp1y, cp2x, cp2y, x, y].iter().all(|v| v.is_finite()) {
            let st = self.c2d_state(element);
            let cp1 = transform_pt(st.current.transform, cp1x, cp1y);
            let cp2 = transform_pt(st.current.transform, cp2x, cp2y);
            let pt = transform_pt(st.current.transform, x, y);
            if st.path.is_empty() {
                st.path.push(CanvasPathOp::MoveTo {
                    x: cp1[0],
                    y: cp1[1],
                });
                st.subpath_start = Some(cp1);
            }
            st.path.push(CanvasPathOp::CubicTo {
                c1x: cp1[0],
                c1y: cp1[1],
                c2x: cp2[0],
                c2y: cp2[1],
                x: pt[0],
                y: pt[1],
            });
            st.last_point = Some(pt);
        }
        Ok(Val::undef())
    }

    fn canvas_arc(&mut self, this: Val<'gc>, args: &[Val<'gc>]) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.path_target_key(this)?;
        let cx = self.to_number(arg(args, 0))?;
        let cy = self.to_number(arg(args, 1))?;
        let r = self.to_number(arg(args, 2))?;
        let start = self.to_number(arg(args, 3))?;
        let end = self.to_number(arg(args, 4))?;
        let ccw = self.to_boolean(arg(args, 5));
        if r < 0.0 {
            return Err(self.dom_exception("IndexSizeError", "arc radius must be non-negative"));
        }
        if ![cx, cy, r, start, end].iter().all(|v| v.is_finite()) {
            return Ok(Val::undef());
        }
        self.push_ellipse_arc(element, cx, cy, r, r, 0.0, start, end, ccw?);
        Ok(Val::undef())
    }

    fn canvas_ellipse(&mut self, this: Val<'gc>, args: &[Val<'gc>]) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.path_target_key(this)?;
        let cx = self.to_number(arg(args, 0))?;
        let cy = self.to_number(arg(args, 1))?;
        let rx = self.to_number(arg(args, 2))?;
        let ry = self.to_number(arg(args, 3))?;
        let rot = self.to_number(arg(args, 4))?;
        let start = self.to_number(arg(args, 5))?;
        let end = self.to_number(arg(args, 6))?;
        let ccw = self.to_boolean(arg(args, 7));
        if rx < 0.0 || ry < 0.0 {
            return Err(self.dom_exception("IndexSizeError", "ellipse radii must be non-negative"));
        }
        if ![cx, cy, rx, ry, rot, start, end]
            .iter()
            .all(|v| v.is_finite())
        {
            return Ok(Val::undef());
        }
        self.push_ellipse_arc(element, cx, cy, rx, ry, rot, start, end, ccw?);
        Ok(Val::undef())
    }

    #[allow(clippy::too_many_arguments)]
    fn push_ellipse_arc(
        &mut self,
        element: u64,
        cx: f64,
        cy: f64,
        rx: f64,
        ry: f64,
        rot: f64,
        start: f64,
        end: f64,
        ccw: bool,
    ) {
        let tau = std::f64::consts::TAU;
        let mut sweep = end - start;
        if ccw {
            if sweep <= -tau {
                sweep = -tau;
            } else {
                while sweep > 0.0 {
                    sweep -= tau;
                }
                if sweep == 0.0 && (end - start).abs() >= tau {
                    sweep = -tau;
                }
            }
        } else if sweep >= tau {
            sweep = tau;
        } else {
            while sweep < 0.0 {
                sweep += tau;
            }
            if sweep == 0.0 && (end - start).abs() >= tau {
                sweep = tau;
            }
        }

        let segments = ((sweep.abs() / std::f64::consts::FRAC_PI_2).ceil() as usize).clamp(1, 8);
        let step = sweep / f64::from(u32::try_from(segments).unwrap_or(1));
        let (sin_r, cos_r) = rot.sin_cos();
        let ellipse_pt = |theta: f64| -> [f64; 2] {
            let (st, ct) = theta.sin_cos();
            let lx = rx * ct;
            let ly = ry * st;
            [cx + lx * cos_r - ly * sin_r, cy + lx * sin_r + ly * cos_r]
        };
        let ellipse_tan = |theta: f64| -> [f64; 2] {
            let (st, ct) = theta.sin_cos();
            let dx = -rx * st;
            let dy = ry * ct;
            [dx * cos_r - dy * sin_r, dx * sin_r + dy * cos_r]
        };

        let st = self.c2d_state(element);
        let ctm = st.current.transform;
        let p0 = transform_pt(ctm, ellipse_pt(start)[0], ellipse_pt(start)[1]);
        if st.path.is_empty() {
            st.path.push(CanvasPathOp::MoveTo { x: p0[0], y: p0[1] });
            st.subpath_start = Some(p0);
        } else {
            st.path.push(CanvasPathOp::LineTo { x: p0[0], y: p0[1] });
        }

        let kappa = (4.0 / 3.0) * (step / 4.0).tan();
        for idx in 0..segments {
            let t0 = start + f64::from(u32::try_from(idx).unwrap_or(0)) * step;
            let t1 = t0 + step;
            let u0 = ellipse_pt(t0);
            let u1 = ellipse_pt(t1);
            let d0 = ellipse_tan(t0);
            let d1 = ellipse_tan(t1);
            let cp1 = transform_pt(ctm, u0[0] + kappa * d0[0], u0[1] + kappa * d0[1]);
            let cp2 = transform_pt(ctm, u1[0] - kappa * d1[0], u1[1] - kappa * d1[1]);
            let end_pt = transform_pt(ctm, u1[0], u1[1]);
            st.path.push(CanvasPathOp::CubicTo {
                c1x: cp1[0],
                c1y: cp1[1],
                c2x: cp2[0],
                c2y: cp2[1],
                x: end_pt[0],
                y: end_pt[1],
            });
            st.last_point = Some(end_pt);
        }
    }

    fn canvas_arc_to(&mut self, this: Val<'gc>, args: &[Val<'gc>]) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.path_target_key(this)?;
        let x1 = self.to_number(arg(args, 0))?;
        let y1 = self.to_number(arg(args, 1))?;
        let x2 = self.to_number(arg(args, 2))?;
        let y2 = self.to_number(arg(args, 3))?;
        let r = self.to_number(arg(args, 4))?;
        if r < 0.0 {
            return Err(self.dom_exception("IndexSizeError", "arcTo radius must be non-negative"));
        }
        if [x1, y1, x2, y2, r].iter().all(|v| v.is_finite()) {
            let st = self.c2d_state(element);
            let p1 = transform_pt(st.current.transform, x1, y1);
            st.path.push(CanvasPathOp::LineTo { x: p1[0], y: p1[1] });
            st.last_point = Some(p1);
        }
        Ok(Val::undef())
    }

    fn canvas_rect(&mut self, this: Val<'gc>, args: &[Val<'gc>]) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.path_target_key(this)?;
        let x = self.to_number(arg(args, 0))?;
        let y = self.to_number(arg(args, 1))?;
        let w = self.to_number(arg(args, 2))?;
        let h = self.to_number(arg(args, 3))?;
        if [x, y, w, h].iter().all(|v| v.is_finite()) {
            let st = self.c2d_state(element);
            let ctm = st.current.transform;
            let p0 = transform_pt(ctm, x, y);
            let p1 = transform_pt(ctm, x + w, y);
            let p2 = transform_pt(ctm, x + w, y + h);
            let p3 = transform_pt(ctm, x, y + h);
            st.path.push(CanvasPathOp::MoveTo { x: p0[0], y: p0[1] });
            st.path.push(CanvasPathOp::LineTo { x: p1[0], y: p1[1] });
            st.path.push(CanvasPathOp::LineTo { x: p2[0], y: p2[1] });
            st.path.push(CanvasPathOp::LineTo { x: p3[0], y: p3[1] });
            st.path.push(CanvasPathOp::Close);
            st.subpath_start = Some(p0);
            st.last_point = Some(p0);
        }
        Ok(Val::undef())
    }

    fn canvas_round_rect(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.canvas_rect(this, args)
    }

    fn canvas_fill_path_op(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.context_cell(this)?;
        let display_p3 = self.context_is_display_p3(cell)?;
        let element = self.context_element(cell)?;
        let fallback = self.scope.get(cell).map_err(fail_gc)?.name.clone();
        let (path_key, even_odd) = self.with_native_roots(|vm| {
            let first_root = args.first().copied().map(|v| vm.root_native(v));
            let second_root = args.get(1).copied().map(|v| vm.root_native(v));
            let path_key = match first_root {
                Some(ref r) => vm.path2d_key(r.get(vm))?,
                None => None,
            };
            let rule_root = if path_key.is_some() {
                second_root
            } else {
                first_root
            };
            let even_odd = if let Some(ref r) = rule_root {
                let rule = r.get(vm);
                if vm.is_undefined(rule) {
                    false
                } else {
                    vm.to_string(rule)? == "evenodd"
                }
            } else {
                false
            };
            Ok((path_key, even_odd))
        })?;
        let bitmap_width = self.bitmap_axis(element, "width", DEFAULT_WIDTH)?;
        let bitmap_height = self.bitmap_axis(element, "height", DEFAULT_HEIGHT)?;
        let (ctm, fallback_path, color, alpha, blend) = {
            let st = self.c2d_state(element);
            if st.current.fill_style == DEFAULT_FILL && fallback != DEFAULT_FILL {
                st.current.fill_style = fallback;
            }
            (
                st.current.transform,
                if path_key.is_none() {
                    st.path.clone()
                } else {
                    Vec::new()
                },
                resolve_fill(&st.current.fill_style, display_p3),
                st.current.global_alpha,
                st.current.blend,
            )
        };
        let commands = match path_key {
            Some(pk) => self
                .canvas2d
                .get(&pk)
                .map(|p| transform_path_ops(&p.path, ctm))
                .unwrap_or_default(),
            None => fallback_path,
        };
        if commands.is_empty() {
            return Ok(Val::undef());
        }
        self.dom_host_call(|host| {
            host.canvas_fill_path(
                element,
                &CanvasPathPaint {
                    bitmap_width,
                    bitmap_height,
                    display_p3,
                    commands: &commands,
                    color,
                    alpha,
                    blend,
                    even_odd,
                },
            )
        })?;
        Ok(Val::undef())
    }

    fn canvas_stroke_path_op(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.context_cell(this)?;
        let display_p3 = self.context_is_display_p3(cell)?;
        let element = self.context_element(cell)?;
        let bitmap_width = self.bitmap_axis(element, "width", DEFAULT_WIDTH)?;
        let bitmap_height = self.bitmap_axis(element, "height", DEFAULT_HEIGHT)?;
        let path_key = match args.first().copied() {
            Some(first) => self.path2d_key(first)?,
            None => None,
        };
        let (ctm, fallback_path, color, alpha, blend, stroke) = {
            let st = self.c2d_state(element);
            let [a, b, c, d, _, _] = st.current.transform;
            let scale = f64::midpoint((a * a + b * b).sqrt(), (c * c + d * d).sqrt());
            let width = st.current.line_width * scale.max(1e-6);
            (
                st.current.transform,
                if path_key.is_none() {
                    st.path.clone()
                } else {
                    Vec::new()
                },
                resolve_fill(&st.current.stroke_style, display_p3),
                st.current.global_alpha,
                st.current.blend,
                CanvasStroke {
                    width,
                    cap: st.current.line_cap,
                    join: st.current.line_join,
                    miter_limit: st.current.miter_limit,
                },
            )
        };
        let commands = match path_key {
            Some(pk) => self
                .canvas2d
                .get(&pk)
                .map(|p| transform_path_ops(&p.path, ctm))
                .unwrap_or_default(),
            None => fallback_path,
        };
        if commands.is_empty() {
            return Ok(Val::undef());
        }
        self.dom_host_call(|host| {
            host.canvas_stroke_path(
                element,
                &CanvasPathPaint {
                    bitmap_width,
                    bitmap_height,
                    display_p3,
                    commands: &commands,
                    color,
                    alpha,
                    blend,
                    even_odd: false,
                },
                stroke,
            )
        })?;
        Ok(Val::undef())
    }

    fn canvas_stroke_rect(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.context_cell(this)?;
        let display_p3 = self.context_is_display_p3(cell)?;
        let element = self.context_element(cell)?;
        let x = self.to_number(arg(args, 0))?;
        let y = self.to_number(arg(args, 1))?;
        let w = self.to_number(arg(args, 2))?;
        let h = self.to_number(arg(args, 3))?;
        if ![x, y, w, h].iter().all(|v| v.is_finite()) {
            return Ok(Val::undef());
        }
        let bitmap_width = self.bitmap_axis(element, "width", DEFAULT_WIDTH)?;
        let bitmap_height = self.bitmap_axis(element, "height", DEFAULT_HEIGHT)?;
        let (ctm, color, alpha, blend, stroke) = {
            let st = self.c2d_state(element);
            let [a, b, c, d, _, _] = st.current.transform;
            let scale = f64::midpoint((a * a + b * b).sqrt(), (c * c + d * d).sqrt());
            (
                st.current.transform,
                resolve_fill(&st.current.stroke_style, display_p3),
                st.current.global_alpha,
                st.current.blend,
                CanvasStroke {
                    width: st.current.line_width * scale.max(1e-6),
                    cap: st.current.line_cap,
                    join: st.current.line_join,
                    miter_limit: st.current.miter_limit,
                },
            )
        };
        let p0 = transform_pt(ctm, x, y);
        let p1 = transform_pt(ctm, x + w, y);
        let p2 = transform_pt(ctm, x + w, y + h);
        let p3 = transform_pt(ctm, x, y + h);
        let commands = [
            CanvasPathOp::MoveTo { x: p0[0], y: p0[1] },
            CanvasPathOp::LineTo { x: p1[0], y: p1[1] },
            CanvasPathOp::LineTo { x: p2[0], y: p2[1] },
            CanvasPathOp::LineTo { x: p3[0], y: p3[1] },
            CanvasPathOp::Close,
        ];
        self.dom_host_call(|host| {
            host.canvas_stroke_path(
                element,
                &CanvasPathPaint {
                    bitmap_width,
                    bitmap_height,
                    display_p3,
                    commands: &commands,
                    color,
                    alpha,
                    blend,
                    even_odd: false,
                },
                stroke,
            )
        })?;
        Ok(Val::undef())
    }

    fn canvas_draw_image_op(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if args.len() < 3 {
            return Err(self.type_error("drawImage requires at least 3 arguments"));
        }
        let cell = self.context_cell(this)?;
        let display_p3 = self.context_is_display_p3(cell)?;
        let dst_element = self.context_element(cell)?;
        let Some(src_handle) = self.canvas_image_source_element(arg(args, 0))? else {
            return Ok(Val::undef());
        };
        let src_w = self.bitmap_axis(src_handle, "width", DEFAULT_WIDTH)?;
        let src_h = self.bitmap_axis(src_handle, "height", DEFAULT_HEIGHT)?;
        if src_w == 0 || src_h == 0 {
            return Ok(Val::undef());
        }
        let dst_w = self.bitmap_axis(dst_element, "width", DEFAULT_WIDTH)?;
        let dst_h = self.bitmap_axis(dst_element, "height", DEFAULT_HEIGHT)?;
        let (sx, sy, sw, sh, dx, dy, dw, dh) = match args.len() {
            3 | 4 => (
                0.0,
                0.0,
                f64::from(src_w),
                f64::from(src_h),
                self.to_number(arg(args, 1))?,
                self.to_number(arg(args, 2))?,
                f64::from(src_w),
                f64::from(src_h),
            ),
            5..=8 => (
                0.0,
                0.0,
                f64::from(src_w),
                f64::from(src_h),
                self.to_number(arg(args, 1))?,
                self.to_number(arg(args, 2))?,
                self.to_number(arg(args, 3))?,
                self.to_number(arg(args, 4))?,
            ),
            _ => (
                self.to_number(arg(args, 1))?,
                self.to_number(arg(args, 2))?,
                self.to_number(arg(args, 3))?,
                self.to_number(arg(args, 4))?,
                self.to_number(arg(args, 5))?,
                self.to_number(arg(args, 6))?,
                self.to_number(arg(args, 7))?,
                self.to_number(arg(args, 8))?,
            ),
        };
        if ![sx, sy, sw, sh, dx, dy, dw, dh]
            .iter()
            .all(|v| v.is_finite())
        {
            return Ok(Val::undef());
        }
        if sw == 0.0 || sh == 0.0 || dw == 0.0 || dh == 0.0 {
            return Ok(Val::undef());
        }
        let (transform, alpha, blend) = {
            let st = self.c2d_state(dst_element);
            (
                st.current.transform,
                st.current.global_alpha,
                st.current.blend,
            )
        };
        self.dom_host_call(|host| {
            host.canvas_draw_image(
                dst_element,
                src_handle,
                CanvasDrawImage {
                    dst_width: dst_w,
                    dst_height: dst_h,
                    display_p3,
                    src_width: src_w,
                    src_height: src_h,
                    sx,
                    sy,
                    sw,
                    sh,
                    dx,
                    dy,
                    dw,
                    dh,
                    transform,
                    alpha,
                    blend,
                },
            )
        })?;
        Ok(Val::undef())
    }

    fn canvas_set_line_dash(
        &mut self,
        this: Val<'gc>,
        segments: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.ctx_element_checked(this)?;
        if !self.is_object(segments)? {
            return Err(self.type_error("setLineDash requires a sequence"));
        }
        let len_val = self.get_str(segments, "length")?;
        let len = value::to_uint32(self.to_number(len_val)?).min(1024);
        let mut dashes = Vec::with_capacity(usize::try_from(len).unwrap_or(0));
        for i in 0..len {
            let v = self.get(segments, PKey::Index(i), segments)?;
            let n = self.to_number(v)?;
            if !n.is_finite() || n < 0.0 {
                return Ok(Val::undef());
            }
            dashes.push(n);
        }
        if dashes.len() % 2 == 1 {
            let dup = dashes.clone();
            dashes.extend(dup);
        }
        self.c2d_state(element).current.line_dash = dashes;
        Ok(Val::undef())
    }

    fn canvas_get_line_dash(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.ctx_element_checked(this)?;
        let dashes = self.c2d_state(element).current.line_dash.clone();
        let arr = self.new_array()?;
        for (i, d) in dashes.iter().enumerate() {
            let idx = u32::try_from(i).unwrap_or(u32::MAX);
            self.create_data_index(arr, idx, Val::number(*d))?;
        }
        #[allow(clippy::cast_precision_loss)]
        self.set_length(arr, dashes.len() as f64)?;
        Ok(arr)
    }

    fn canvas_measure_text(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.ctx_element_checked(this)?;
        let text = self.to_string(arg(args, 0))?;
        let font = self.c2d_state(element).current.font.clone();
        let font_size = parse_font_size(&font);
        #[allow(clippy::cast_precision_loss)]
        let width = (text.chars().count() as f64) * font_size * 0.6;
        let ascent = font_size * 0.8;
        let descent = font_size * 0.2;
        let actual_ascent = font_size * 0.7;
        let actual_descent = font_size * 0.2;
        let proto = self.canvas_proto(TEXT_METRICS_PROTO_KEY)?;
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_TEXT_METRICS);
            cell.proto = token.field(proto);
            cell
        })?;
        let values = [
            ("\0width", width),
            ("\0actualBoundingBoxLeft", 0.0),
            ("\0actualBoundingBoxRight", width),
            ("\0fontBoundingBoxAscent", ascent),
            ("\0fontBoundingBoxDescent", descent),
            ("\0actualBoundingBoxAscent", actual_ascent),
            ("\0actualBoundingBoxDescent", actual_descent),
            ("\0emHeightAscent", ascent),
            ("\0emHeightDescent", descent),
            ("\0hangingBaseline", ascent),
            ("\0alphabeticBaseline", 0.0),
            ("\0ideographicBaseline", -descent),
        ];
        for (key, value) in values {
            self.def_val(
                cell,
                &PKey::Str(key.into()),
                Val::number(value),
                true,
                false,
                true,
            )?;
        }
        Ok(Val::from_cell(cell))
    }

    fn is_canvas_style_object(&mut self, value: Val<'gc>) -> Result<bool, Fail<'gc>> {
        let Some(cell) = value.cell else {
            return Ok(false);
        };
        Ok(matches!(
            self.kind(cell)?,
            KIND_CANVAS_GRADIENT | KIND_CANVAS_PATTERN
        ))
    }

    fn canvas_proto(&mut self, key: &str) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let cache = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_CACHE_ROOT)
            .map_err(fail_gc)?;
        let proto = self.get_str(Val::from_cell(cache), key)?;
        proto
            .cell
            .ok_or_else(|| host("canvas prototype is not installed"))
    }
}

fn transform_pt(m: [f64; 6], x: f64, y: f64) -> [f64; 2] {
    [m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5]]
}

fn mul_affine(lhs: [f64; 6], rhs: [f64; 6]) -> [f64; 6] {
    [
        lhs[0] * rhs[0] + lhs[2] * rhs[1],
        lhs[1] * rhs[0] + lhs[3] * rhs[1],
        lhs[0] * rhs[2] + lhs[2] * rhs[3],
        lhs[1] * rhs[2] + lhs[3] * rhs[3],
        lhs[0] * rhs[4] + lhs[2] * rhs[5] + lhs[4],
        lhs[1] * rhs[4] + lhs[3] * rhs[5] + lhs[5],
    ]
}

fn arg<'gc>(args: &[Val<'gc>], index: usize) -> Val<'gc> {
    args.get(index).copied().unwrap_or_else(Val::undef)
}

const fn color_space_str(display_p3: bool) -> &'static str {
    if display_p3 { "display-p3" } else { "srgb" }
}

const fn predefined_space(display_p3: bool) -> PredefinedColorSpace {
    if display_p3 {
        PredefinedColorSpace::DisplayP3
    } else {
        PredefinedColorSpace::Srgb
    }
}

fn checked_image_bytes(width: u32, height: u32) -> Option<usize> {
    let w = u64::from(width);
    let h = u64::from(height);
    if w > MAX_IMAGE_DATA_EDGE || h > MAX_IMAGE_DATA_EDGE {
        return None;
    }
    let bytes = w.checked_mul(h)?.checked_mul(4)?;
    if bytes > MAX_IMAGE_DATA_BYTES {
        return None;
    }
    usize::try_from(bytes).ok()
}

/// Resolves a stored CSS color to straight RGBA8 bytes in the canvas backing
/// color space (`srgb` or `display-p3`), applying CSS Color 4 §13.2 perceptual
/// Oklch chroma gamut mapping.
fn resolve_fill(style: &str, display_p3: bool) -> [u8; 4] {
    parse_color(style).map_or([0, 0, 0, 255], |color| {
        if display_p3 {
            color.resolve_gamut_mapped_display_p3(Rgba::BLACK, false)
        } else {
            color.resolve_gamut_mapped_srgb(Rgba::BLACK, false)
        }
    })
}

/// HTML reflection of an unsigned long with `default` when the attribute is
/// missing, not a non-negative integer, or above `2^31 - 1`.
fn reflected_unsigned(value: Option<&str>, default: u32) -> u32 {
    let Some(value) = value else {
        return default;
    };
    let bytes = value.as_bytes();
    let mut index = 0;
    while index < bytes.len() && is_html_whitespace(bytes[index]) {
        index += 1;
    }
    if index >= bytes.len() || !bytes[index].is_ascii_digit() {
        return default;
    }
    let mut number: u64 = 0;
    while index < bytes.len() && bytes[index].is_ascii_digit() {
        let digit = u64::from(bytes[index] - b'0');
        number = number.saturating_mul(10).saturating_add(digit);
        index += 1;
    }
    if number > 2_147_483_647 {
        return default;
    }
    u32::try_from(number).unwrap_or(default)
}

/// ASCII whitespace from WHATWG Infra.
fn is_html_whitespace(byte: u8) -> bool {
    matches!(byte, b'\t' | b'\n' | b'\x0C' | b'\r' | b' ')
}

/// Applies affine transform `ctm` to every coordinate in `ops`.
fn transform_path_ops(ops: &[CanvasPathOp], ctm: [f64; 6]) -> Vec<CanvasPathOp> {
    if ctm == [1.0, 0.0, 0.0, 1.0, 0.0, 0.0] {
        return ops.to_vec();
    }
    ops.iter()
        .map(|op| match *op {
            CanvasPathOp::MoveTo { x, y } => {
                let p = transform_pt(ctm, x, y);
                CanvasPathOp::MoveTo { x: p[0], y: p[1] }
            }
            CanvasPathOp::LineTo { x, y } => {
                let p = transform_pt(ctm, x, y);
                CanvasPathOp::LineTo { x: p[0], y: p[1] }
            }
            CanvasPathOp::QuadTo { cx, cy, x, y } => {
                let c = transform_pt(ctm, cx, cy);
                let p = transform_pt(ctm, x, y);
                CanvasPathOp::QuadTo {
                    cx: c[0],
                    cy: c[1],
                    x: p[0],
                    y: p[1],
                }
            }
            CanvasPathOp::CubicTo {
                c1x,
                c1y,
                c2x,
                c2y,
                x,
                y,
            } => {
                let c1 = transform_pt(ctm, c1x, c1y);
                let c2 = transform_pt(ctm, c2x, c2y);
                let p = transform_pt(ctm, x, y);
                CanvasPathOp::CubicTo {
                    c1x: c1[0],
                    c1y: c1[1],
                    c2x: c2[0],
                    c2y: c2[1],
                    x: p[0],
                    y: p[1],
                }
            }
            CanvasPathOp::Close => CanvasPathOp::Close,
        })
        .collect()
}

/// Parses an SVG 2 §9.3 path data string into `CanvasPathOp` commands.
///
/// Spec: SVG 2 §9.3 (path data grammar) and Appendix B.2.4 (elliptical arc
/// conversion from endpoint to center parameterization). Malformed syntax stops
/// parsing at the offending token, preserving preceding valid segments per spec.
#[allow(clippy::too_many_lines)]
fn parse_svg_path_data(input: &str, state: &mut Canvas2dState) {
    struct Cursor<'a> {
        bytes: &'a [u8],
        pos: usize,
    }
    impl Cursor<'_> {
        fn skip_ws_comma(&mut self) {
            while self.pos < self.bytes.len()
                && matches!(
                    self.bytes[self.pos],
                    b' ' | b'\t' | b'\r' | b'\n' | b'\x0C' | b','
                )
            {
                self.pos += 1;
            }
        }
        fn peek(&self) -> Option<u8> {
            self.bytes.get(self.pos).copied()
        }
        fn next_flag(&mut self) -> Option<bool> {
            self.skip_ws_comma();
            match self.peek()? {
                b'0' => {
                    self.pos += 1;
                    Some(false)
                }
                b'1' => {
                    self.pos += 1;
                    Some(true)
                }
                _ => None,
            }
        }
        fn next_number(&mut self) -> Option<f64> {
            self.skip_ws_comma();
            let start = self.pos;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            let mut has_digits = false;
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                has_digits = true;
                self.pos += 1;
            }
            if self.peek() == Some(b'.') {
                self.pos += 1;
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    has_digits = true;
                    self.pos += 1;
                }
            }
            if !has_digits {
                self.pos = start;
                return None;
            }
            if matches!(self.peek(), Some(b'e' | b'E')) {
                let exp_start = self.pos;
                self.pos += 1;
                if matches!(self.peek(), Some(b'+' | b'-')) {
                    self.pos += 1;
                }
                let mut exp_digits = false;
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    exp_digits = true;
                    self.pos += 1;
                }
                if !exp_digits {
                    self.pos = exp_start;
                }
            }
            std::str::from_utf8(&self.bytes[start..self.pos])
                .ok()
                .and_then(|s| s.parse::<f64>().ok())
                .filter(|v| v.is_finite())
        }
    }

    let mut cur = Cursor {
        bytes: input.as_bytes(),
        pos: 0,
    };
    let mut cmd: u8 = 0;
    let mut cx = 0.0f64;
    let mut cy = 0.0f64;
    let mut sx = 0.0f64;
    let mut sy = 0.0f64;
    let mut last_ctrl: Option<[f64; 2]> = None;
    let mut prev_cmd: u8 = 0;

    loop {
        cur.skip_ws_comma();
        let Some(b) = cur.peek() else {
            break;
        };
        if b.is_ascii_alphabetic() {
            cmd = b;
            cur.pos += 1;
        } else if cmd == 0 {
            break;
        }
        let rel = cmd.is_ascii_lowercase();
        match cmd.to_ascii_uppercase() {
            b'M' => {
                let (Some(x), Some(y)) = (cur.next_number(), cur.next_number()) else {
                    break;
                };
                cx = if rel { cx + x } else { x };
                cy = if rel { cy + y } else { y };
                sx = cx;
                sy = cy;
                state.path.push(CanvasPathOp::MoveTo { x: cx, y: cy });
                state.subpath_start = Some([sx, sy]);
                state.last_point = Some([cx, cy]);
                last_ctrl = None;
                prev_cmd = cmd;
                // Subsequent coordinate pairs after M/m are implicit L/l (SVG 2 §9.3.2).
                cmd = if rel { b'l' } else { b'L' };
            }
            b'L' => {
                let (Some(x), Some(y)) = (cur.next_number(), cur.next_number()) else {
                    break;
                };
                cx = if rel { cx + x } else { x };
                cy = if rel { cy + y } else { y };
                state.path.push(CanvasPathOp::LineTo { x: cx, y: cy });
                state.last_point = Some([cx, cy]);
                last_ctrl = None;
                prev_cmd = cmd;
            }
            b'H' => {
                let Some(x) = cur.next_number() else {
                    break;
                };
                cx = if rel { cx + x } else { x };
                state.path.push(CanvasPathOp::LineTo { x: cx, y: cy });
                state.last_point = Some([cx, cy]);
                last_ctrl = None;
                prev_cmd = cmd;
            }
            b'V' => {
                let Some(y) = cur.next_number() else {
                    break;
                };
                cy = if rel { cy + y } else { y };
                state.path.push(CanvasPathOp::LineTo { x: cx, y: cy });
                state.last_point = Some([cx, cy]);
                last_ctrl = None;
                prev_cmd = cmd;
            }
            b'C' => {
                let (Some(x1), Some(y1), Some(x2), Some(y2), Some(x), Some(y)) = (
                    cur.next_number(),
                    cur.next_number(),
                    cur.next_number(),
                    cur.next_number(),
                    cur.next_number(),
                    cur.next_number(),
                ) else {
                    break;
                };
                let (c1x, c1y, c2x, c2y, nx, ny) = if rel {
                    (cx + x1, cy + y1, cx + x2, cy + y2, cx + x, cy + y)
                } else {
                    (x1, y1, x2, y2, x, y)
                };
                state.path.push(CanvasPathOp::CubicTo {
                    c1x,
                    c1y,
                    c2x,
                    c2y,
                    x: nx,
                    y: ny,
                });
                last_ctrl = Some([c2x, c2y]);
                cx = nx;
                cy = ny;
                state.last_point = Some([cx, cy]);
                prev_cmd = cmd;
            }
            b'S' => {
                let (Some(x2), Some(y2), Some(x), Some(y)) = (
                    cur.next_number(),
                    cur.next_number(),
                    cur.next_number(),
                    cur.next_number(),
                ) else {
                    break;
                };
                let [c1x, c1y] = if matches!(prev_cmd.to_ascii_uppercase(), b'C' | b'S')
                    && let Some([px, py]) = last_ctrl
                {
                    [2.0 * cx - px, 2.0 * cy - py]
                } else {
                    [cx, cy]
                };
                let (c2x, c2y, nx, ny) = if rel {
                    (cx + x2, cy + y2, cx + x, cy + y)
                } else {
                    (x2, y2, x, y)
                };
                state.path.push(CanvasPathOp::CubicTo {
                    c1x,
                    c1y,
                    c2x,
                    c2y,
                    x: nx,
                    y: ny,
                });
                last_ctrl = Some([c2x, c2y]);
                cx = nx;
                cy = ny;
                state.last_point = Some([cx, cy]);
                prev_cmd = cmd;
            }
            b'Q' => {
                let (Some(qx), Some(qy), Some(x), Some(y)) = (
                    cur.next_number(),
                    cur.next_number(),
                    cur.next_number(),
                    cur.next_number(),
                ) else {
                    break;
                };
                let (qcx, qcy, nx, ny) = if rel {
                    (cx + qx, cy + qy, cx + x, cy + y)
                } else {
                    (qx, qy, x, y)
                };
                state.path.push(CanvasPathOp::QuadTo {
                    cx: qcx,
                    cy: qcy,
                    x: nx,
                    y: ny,
                });
                last_ctrl = Some([qcx, qcy]);
                cx = nx;
                cy = ny;
                state.last_point = Some([cx, cy]);
                prev_cmd = cmd;
            }
            b'T' => {
                let (Some(x), Some(y)) = (cur.next_number(), cur.next_number()) else {
                    break;
                };
                let [qcx, qcy] = if matches!(prev_cmd.to_ascii_uppercase(), b'Q' | b'T')
                    && let Some([px, py]) = last_ctrl
                {
                    [2.0 * cx - px, 2.0 * cy - py]
                } else {
                    [cx, cy]
                };
                let (nx, ny) = if rel { (cx + x, cy + y) } else { (x, y) };
                state.path.push(CanvasPathOp::QuadTo {
                    cx: qcx,
                    cy: qcy,
                    x: nx,
                    y: ny,
                });
                last_ctrl = Some([qcx, qcy]);
                cx = nx;
                cy = ny;
                state.last_point = Some([cx, cy]);
                prev_cmd = cmd;
            }
            b'A' => {
                let (
                    Some(rx),
                    Some(ry),
                    Some(x_rot_deg),
                    Some(large_arc),
                    Some(sweep),
                    Some(x),
                    Some(y),
                ) = (
                    cur.next_number(),
                    cur.next_number(),
                    cur.next_number(),
                    cur.next_flag(),
                    cur.next_flag(),
                    cur.next_number(),
                    cur.next_number(),
                )
                else {
                    break;
                };
                let (nx, ny) = if rel { (cx + x, cy + y) } else { (x, y) };
                svg_arc_to_cubics(
                    cx,
                    cy,
                    rx,
                    ry,
                    x_rot_deg,
                    large_arc,
                    sweep,
                    nx,
                    ny,
                    &mut state.path,
                );
                cx = nx;
                cy = ny;
                state.last_point = Some([cx, cy]);
                last_ctrl = None;
                prev_cmd = cmd;
            }
            b'Z' => {
                state.path.push(CanvasPathOp::Close);
                cx = sx;
                cy = sy;
                state.last_point = Some([cx, cy]);
                last_ctrl = None;
                prev_cmd = cmd;
                cmd = 0;
            }
            _ => break,
        }
    }
}

/// Converts an SVG elliptical arc (SVG 2 Appendix B.2.4) into cubic Bezier segments.
#[allow(
    clippy::too_many_arguments,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
fn svg_arc_to_cubics(
    x1: f64,
    y1: f64,
    rx_in: f64,
    ry_in: f64,
    x_rot_deg: f64,
    large_arc: bool,
    sweep: bool,
    x2: f64,
    y2: f64,
    out: &mut Vec<CanvasPathOp>,
) {
    if (x1 - x2).abs() < 1e-12 && (y1 - y2).abs() < 1e-12 {
        return;
    }
    let mut rx = rx_in.abs();
    let mut ry = ry_in.abs();
    if rx < 1e-12 || ry < 1e-12 {
        out.push(CanvasPathOp::LineTo { x: x2, y: y2 });
        return;
    }
    let phi = x_rot_deg.to_radians();
    let (sin_phi, cos_phi) = phi.sin_cos();
    let dx = (x1 - x2) * 0.5;
    let dy = (y1 - y2) * 0.5;
    let x1p = cos_phi * dx + sin_phi * dy;
    let y1p = -sin_phi * dx + cos_phi * dy;
    let lambda = (x1p * x1p) / (rx * rx) + (y1p * y1p) / (ry * ry);
    if lambda > 1.0 {
        let s = lambda.sqrt();
        rx *= s;
        ry *= s;
    }
    let rx2 = rx * rx;
    let ry2 = ry * ry;
    let x1p2 = x1p * x1p;
    let y1p2 = y1p * y1p;
    let denom = rx2 * y1p2 + ry2 * x1p2;
    if denom < 1e-18 {
        out.push(CanvasPathOp::LineTo { x: x2, y: y2 });
        return;
    }
    let num = (rx2 * ry2 - denom).max(0.0);
    let sign = if large_arc == sweep { -1.0 } else { 1.0 };
    let coeff = sign * (num / denom).sqrt();
    let cxp = coeff * (rx * y1p / ry);
    let cyp = coeff * (-ry * x1p / rx);
    let mid_x = f64::midpoint(x1, x2);
    let mid_y = f64::midpoint(y1, y2);
    let cx = cos_phi * cxp - sin_phi * cyp + mid_x;
    let cy = sin_phi * cxp + cos_phi * cyp + mid_y;
    let vec_angle = |ux: f64, uy: f64, vx: f64, vy: f64| -> f64 {
        let dot = ux * vx + uy * vy;
        let len = ((ux * ux + uy * uy) * (vx * vx + vy * vy)).sqrt();
        if len < 1e-18 {
            return 0.0;
        }
        let ang = (dot / len).clamp(-1.0, 1.0).acos();
        if ux * vy - uy * vx < 0.0 { -ang } else { ang }
    };
    let vx1 = (x1p - cxp) / rx;
    let vy1 = (y1p - cyp) / ry;
    let vx2 = (-x1p - cxp) / rx;
    let vy2 = (-y1p - cyp) / ry;
    let theta1 = vec_angle(1.0, 0.0, vx1, vy1);
    let mut dtheta = vec_angle(vx1, vy1, vx2, vy2);
    if !sweep && dtheta > 0.0 {
        dtheta -= std::f64::consts::TAU;
    } else if sweep && dtheta < 0.0 {
        dtheta += std::f64::consts::TAU;
    }
    let segs = (dtheta.abs() / std::f64::consts::FRAC_PI_2).ceil().max(1.0) as usize;
    let step = dtheta / segs as f64;
    let k = (4.0 / 3.0) * (step * 0.25).tan();
    let map = |ux: f64, uy: f64| -> (f64, f64) {
        let ex = rx * ux;
        let ey = ry * uy;
        (
            cos_phi * ex - sin_phi * ey + cx,
            sin_phi * ex + cos_phi * ey + cy,
        )
    };
    for i in 0..segs {
        let a0 = theta1 + step * i as f64;
        let a1 = a0 + step;
        let (s0, c0) = a0.sin_cos();
        let (s1, c1) = a1.sin_cos();
        let (c1x, c1y) = map(c0 - k * s0, s0 + k * c0);
        let (c2x, c2y) = map(c1 + k * s1, s1 - k * c1);
        let (ex, ey) = if i + 1 == segs { (x2, y2) } else { map(c1, s1) };
        out.push(CanvasPathOp::CubicTo {
            c1x,
            c1y,
            c2x,
            c2y,
            x: ex,
            y: ey,
        });
    }
}

// --- Canvas 2D completion, TextMetrics, gradients, patterns, ImageData ---

type CanvasStringField = for<'a> fn(&'a CanvasSaved) -> &'a str;
type CanvasStringSet = for<'a> fn(&'a mut CanvasSaved, &'a str);

fn call_extra<'gc>(
    vm: &mut Interp<'gc>,
    id: u32,
    this: Val<'gc>,
    args: &[Val<'gc>],
    new_target: Val<'gc>,
    construct: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    let arg = |index: usize| args.get(index).copied().unwrap_or_else(Val::undef);
    match id {
        N_CANVAS_IS_CONTEXT_LOST => {
            let _ = vm.ctx_element_checked(this)?;
            Ok(Val::bool(false))
        }
        N_CANVAS_IMAGE_SMOOTHING_ENABLED => {
            vm.canvas_state_bool(this, |s| s.image_smoothing_enabled)
        }
        N_CANVAS_IMAGE_SMOOTHING_ENABLED_SET => {
            let value = vm.to_boolean(arg(0))?;
            vm.canvas_set_state_bool(this, value, |s, v| s.image_smoothing_enabled = v)
        }
        N_CANVAS_IMAGE_SMOOTHING_QUALITY => {
            vm.canvas_state_string(this, |s| &s.image_smoothing_quality)
        }
        N_CANVAS_IMAGE_SMOOTHING_QUALITY_SET => vm.canvas_set_state_enum(
            this,
            arg(0),
            |s, v| v.clone_into(&mut s.image_smoothing_quality),
            &["low", "medium", "high"],
        ),
        N_CANVAS_CREATE_LINEAR_GRADIENT => {
            let _ = vm.ctx_element_checked(this)?;
            let values = vm.canvas_finite_args(args, 4)?;
            if let Some(values) = values {
                vm.canvas_create_gradient(0, &values)
            } else {
                Ok(Val::null())
            }
        }
        N_CANVAS_CREATE_RADIAL_GRADIENT => {
            let _ = vm.ctx_element_checked(this)?;
            let values = vm.canvas_finite_args(args, 6)?;
            if let Some(values) = values {
                if values[2] < 0.0 || values[5] < 0.0 {
                    return Err(vm.dom_exception(
                        "IndexSizeError",
                        "createRadialGradient radii must be non-negative",
                    ));
                }
                vm.canvas_create_gradient(1, &values)
            } else {
                Ok(Val::null())
            }
        }
        N_CANVAS_CREATE_CONIC_GRADIENT => {
            let _ = vm.ctx_element_checked(this)?;
            let values = vm.canvas_finite_args(args, 3)?;
            if let Some(values) = values {
                vm.canvas_create_gradient(2, &values)
            } else {
                Ok(Val::null())
            }
        }
        N_CANVAS_CREATE_PATTERN => vm.canvas_create_pattern(this, arg(0), arg(1)),
        N_CANVAS_FILTER => vm.canvas_state_string(this, |s| &s.filter),
        N_CANVAS_FILTER_SET => vm.canvas_set_state_string(this, arg(0), |s, v| {
            v.clone_into(&mut s.filter);
        }),
        N_CANVAS_IS_POINT_IN_PATH => vm.canvas_is_point_in_path(this, args, false),
        N_CANVAS_IS_POINT_IN_STROKE => vm.canvas_is_point_in_path(this, args, true),
        N_CANVAS_DRAW_FOCUS_IF_NEEDED => vm.canvas_draw_focus_if_needed(this, args),
        N_CANVAS_LANG => vm.canvas_state_string(this, |s| &s.lang),
        N_CANVAS_LANG_SET => vm.canvas_set_state_string(this, arg(0), |s, v| {
            v.clone_into(&mut s.lang);
        }),
        N_CANVAS_TEXT_ALIGN => vm.canvas_state_string(this, |s| &s.text_align),
        N_CANVAS_TEXT_ALIGN_SET => vm.canvas_set_state_enum(
            this,
            arg(0),
            |s, v| v.clone_into(&mut s.text_align),
            &["start", "end", "left", "right", "center"],
        ),
        N_CANVAS_TEXT_BASELINE => vm.canvas_state_string(this, |s| &s.text_baseline),
        N_CANVAS_TEXT_BASELINE_SET => vm.canvas_set_state_enum(
            this,
            arg(0),
            |s, v| v.clone_into(&mut s.text_baseline),
            &[
                "top",
                "hanging",
                "middle",
                "alphabetic",
                "ideographic",
                "bottom",
            ],
        ),
        N_CANVAS_DIRECTION => vm.canvas_state_string(this, |s| &s.direction),
        N_CANVAS_DIRECTION_SET => vm.canvas_set_state_enum(
            this,
            arg(0),
            |s, v| v.clone_into(&mut s.direction),
            &["ltr", "rtl", "inherit"],
        ),
        N_CANVAS_LETTER_SPACING => vm.canvas_state_string(this, |s| &s.letter_spacing),
        N_CANVAS_LETTER_SPACING_SET => vm.canvas_set_state_string(this, arg(0), |s, v| {
            v.clone_into(&mut s.letter_spacing);
        }),
        N_CANVAS_FONT_KERNING => vm.canvas_state_string(this, |s| &s.font_kerning),
        N_CANVAS_FONT_KERNING_SET => vm.canvas_set_state_enum(
            this,
            arg(0),
            |s, v| v.clone_into(&mut s.font_kerning),
            &["auto", "normal", "none"],
        ),
        N_CANVAS_FONT_STRETCH => vm.canvas_state_string(this, |s| &s.font_stretch),
        N_CANVAS_FONT_STRETCH_SET => vm.canvas_set_state_enum(
            this,
            arg(0),
            |s, v| v.clone_into(&mut s.font_stretch),
            &[
                "ultra-condensed",
                "extra-condensed",
                "condensed",
                "semi-condensed",
                "normal",
                "semi-expanded",
                "expanded",
                "extra-expanded",
                "ultra-expanded",
            ],
        ),
        N_CANVAS_FONT_VARIANT_CAPS => vm.canvas_state_string(this, |s| &s.font_variant_caps),
        N_CANVAS_FONT_VARIANT_CAPS_SET => vm.canvas_set_state_enum(
            this,
            arg(0),
            |s, v| v.clone_into(&mut s.font_variant_caps),
            &[
                "normal",
                "small-caps",
                "all-small-caps",
                "petite-caps",
                "all-petite-caps",
                "unicase",
                "titling-caps",
            ],
        ),
        N_CANVAS_TEXT_RENDERING => vm.canvas_state_string(this, |s| &s.text_rendering),
        N_CANVAS_TEXT_RENDERING_SET => vm.canvas_set_state_enum(
            this,
            arg(0),
            |s, v| v.clone_into(&mut s.text_rendering),
            &[
                "auto",
                "optimizeSpeed",
                "optimizeLegibility",
                "geometricPrecision",
            ],
        ),
        N_CANVAS_WORD_SPACING => vm.canvas_state_string(this, |s| &s.word_spacing),
        N_CANVAS_WORD_SPACING_SET => vm.canvas_set_state_string(this, arg(0), |s, v| {
            v.clone_into(&mut s.word_spacing);
        }),
        N_CANVAS_GRADIENT_ADD_COLOR_STOP => vm.canvas_gradient_add_color_stop(this, arg(0), arg(1)),
        N_CANVAS_PATTERN_SET_TRANSFORM => vm.canvas_pattern_set_transform(this, arg(0)),
        N_TEXT_METRICS_WIDTH..=N_TEXT_METRICS_IDEOGRAPHIC => vm.text_metrics_value(this, id),
        N_IMAGE_DATA_WIDTH..=N_IMAGE_DATA_COLOR_SPACE => vm.image_data_attribute(this, id),
        N_OFFSCREEN_CANVAS_CTOR => vm.offscreen_canvas_constructor(args, new_target, construct),
        N_OFFSCREEN_WIDTH => vm.offscreen_dimension(this, "width"),
        N_OFFSCREEN_WIDTH_SET => vm.offscreen_set_dimension(this, "width", arg(0)),
        N_OFFSCREEN_HEIGHT => vm.offscreen_dimension(this, "height"),
        N_OFFSCREEN_HEIGHT_SET => vm.offscreen_set_dimension(this, "height", arg(0)),
        N_OFFSCREEN_GET_CONTEXT => vm.offscreen_get_context(this, args),
        N_OFFSCREEN_TRANSFER_TO_BITMAP => vm.offscreen_transfer_to_image_bitmap(this),
        N_OFFSCREEN_CONVERT_TO_BLOB => vm.offscreen_convert_to_blob(this, arg(0)),
        N_OFFSCREEN_ON_CONTEXT_LOST => vm.offscreen_event_handler(this, true),
        N_OFFSCREEN_ON_CONTEXT_LOST_SET => vm.offscreen_set_event_handler(this, true, arg(0)),
        N_OFFSCREEN_ON_CONTEXT_RESTORED => vm.offscreen_event_handler(this, false),
        N_OFFSCREEN_ON_CONTEXT_RESTORED_SET => vm.offscreen_set_event_handler(this, false, arg(0)),
        N_IMAGE_BITMAP_WIDTH => vm.image_bitmap_dimension(this, "width"),
        N_IMAGE_BITMAP_HEIGHT => vm.image_bitmap_dimension(this, "height"),
        N_IMAGE_BITMAP_CLOSE => vm.image_bitmap_close(this),
        N_IBR_CANVAS => vm.bitmap_renderer_canvas(this),
        N_IBR_TRANSFER_FROM_IMAGE_BITMAP => {
            vm.bitmap_renderer_transfer_from_image_bitmap(this, arg(0))
        }
        N_CANVAS_TO_DATA_URL => vm.canvas_to_data_url(this, arg(0)),
        N_CANVAS_TO_BLOB => vm.canvas_to_blob(this, args, arg(0)),
        N_CANVAS_TRANSFER_CONTROL => vm.canvas_transfer_control_to_offscreen(this),
        _ => Err(host("unknown canvas extension native id")),
    }
}

impl<'gc> Interp<'gc> {
    fn canvas_state_string(
        &mut self,
        this: Val<'gc>,
        field: CanvasStringField,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.ctx_element_checked(this)?;
        let text = field(&self.c2d_state(element).current).to_owned();
        self.new_string(&text)
    }

    fn canvas_state_bool(
        &mut self,
        this: Val<'gc>,
        field: fn(&CanvasSaved) -> bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.ctx_element_checked(this)?;
        Ok(Val::bool(field(&self.c2d_state(element).current)))
    }

    fn canvas_set_state_bool(
        &mut self,
        this: Val<'gc>,
        value: bool,
        set: fn(&mut CanvasSaved, bool),
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.ctx_element_checked(this)?;
        set(&mut self.c2d_state(element).current, value);
        Ok(Val::undef())
    }

    fn canvas_set_state_string(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
        set: CanvasStringSet,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.ctx_element_checked(this)?;
        let text = self.to_string(value)?;
        set(&mut self.c2d_state(element).current, &text);
        Ok(Val::undef())
    }

    fn canvas_set_state_enum(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
        set: CanvasStringSet,
        allowed: &[&str],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.ctx_element_checked(this)?;
        let text = self.to_string(value)?;
        if allowed.contains(&text.as_str()) {
            set(&mut self.c2d_state(element).current, &text);
        }
        Ok(Val::undef())
    }

    fn canvas_finite_args(
        &mut self,
        args: &[Val<'gc>],
        count: usize,
    ) -> Result<Option<Vec<f64>>, Fail<'gc>> {
        let mut values = Vec::with_capacity(count);
        for index in 0..count {
            let value = args.get(index).copied().unwrap_or_else(Val::undef);
            let number = self.to_number(value)?;
            if !number.is_finite() {
                return Err(self.type_error("double argument is not finite"));
            }
            values.push(number);
        }
        Ok(Some(values))
    }

    fn canvas_create_gradient(&mut self, kind: u32, params: &[f64]) -> Result<Val<'gc>, Fail<'gc>> {
        let proto = self.canvas_proto(GRADIENT_PROTO_KEY)?;
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_CANVAS_GRADIENT);
            cell.proto = token.field(proto);
            cell.primitive_id = kind;
            cell
        })?;
        let stops = self.new_array()?;
        self.def_val(
            cell,
            &PKey::Str(KEY_GRADIENT_STOPS.into()),
            stops,
            true,
            false,
            true,
        )?;
        let params_array = self.new_array()?;
        for (index, value) in params.iter().enumerate() {
            let idx = u32::try_from(index).unwrap_or(u32::MAX);
            self.create_data_index(params_array, idx, Val::number(*value))?;
        }
        #[allow(clippy::cast_precision_loss)]
        self.set_length(params_array, params.len() as f64)?;
        self.def_val(
            cell,
            &PKey::Str(KEY_GRADIENT_TYPE.into()),
            Val::number(f64::from(kind)),
            true,
            false,
            true,
        )?;
        self.def_val(
            cell,
            &PKey::Str("\0params".into()),
            params_array,
            true,
            false,
            true,
        )?;
        Ok(Val::from_cell(cell))
    }

    fn canvas_gradient_add_color_stop(
        &mut self,
        this: Val<'gc>,
        offset: Val<'gc>,
        color: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.kind(cell)? != KIND_CANVAS_GRADIENT {
            return Err(self.type_error("Illegal invocation"));
        }
        let offset = self.to_number(offset)?;
        if !offset.is_finite() {
            return Err(self.type_error("CanvasGradient stop offset is not finite"));
        }
        if !(0.0..=1.0).contains(&offset) {
            return Err(self.dom_exception(
                "IndexSizeError",
                "CanvasGradient color stop offset must be in [0, 1]",
            ));
        }
        let color_text = self.to_string(color)?;
        if parse_color(&color_text).is_err() {
            return Err(self.dom_exception(
                "SyntaxError",
                "CanvasGradient color stop is not a valid CSS color",
            ));
        }
        let stops = self.get_str(Val::from_cell(cell), KEY_GRADIENT_STOPS)?;
        let length = self.get_str(stops, "length")?;
        let length = self.as_number(length).unwrap_or(0.0).max(0.0);
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let index = length as u32;
        let stop = self.new_object()?;
        let color_v = self.new_string(&color_text)?;
        self.create_data_str(stop, "offset", Val::number(offset))?;
        self.create_data_str(stop, "color", color_v)?;
        self.create_data_index(stops, index, stop)?;
        self.set_length(stops, f64::from(index.saturating_add(1)))?;
        Ok(Val::undef())
    }

    fn canvas_create_pattern(
        &mut self,
        this: Val<'gc>,
        image: Val<'gc>,
        repetition: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let _ = self.ctx_element_checked(this)?;
        let repetition = if self.is_null(repetition) {
            String::new()
        } else {
            self.to_string(repetition)?
        };
        let repetition = if repetition.is_empty() {
            "repeat".to_owned()
        } else {
            repetition
        };
        if !matches!(
            repetition.as_str(),
            "repeat" | "repeat-x" | "repeat-y" | "no-repeat"
        ) {
            return Ok(Val::null());
        }
        let Some(source_element) = self.canvas_image_source_element(image)? else {
            return Ok(Val::null());
        };
        let width = self.bitmap_axis(source_element, "width", DEFAULT_WIDTH)?;
        let height = self.bitmap_axis(source_element, "height", DEFAULT_HEIGHT)?;
        if width == 0 || height == 0 {
            return Ok(Val::null());
        }
        let proto = self.canvas_proto(PATTERN_PROTO_KEY)?;
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_CANVAS_PATTERN);
            cell.proto = token.field(proto);
            cell.text = source_element.to_string();
            cell.name = repetition;
            cell
        })?;
        let identity = self.new_array()?;
        for (index, value) in [1.0, 0.0, 0.0, 1.0, 0.0, 0.0].iter().enumerate() {
            let idx = u32::try_from(index).unwrap_or(u32::MAX);
            self.create_data_index(identity, idx, Val::number(*value))?;
        }
        self.set_length(identity, 6.0)?;
        self.def_val(
            cell,
            &PKey::Str(KEY_PATTERN_TRANSFORM.into()),
            identity,
            true,
            false,
            true,
        )?;
        Ok(Val::from_cell(cell))
    }

    fn canvas_pattern_set_transform(
        &mut self,
        this: Val<'gc>,
        transform: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.kind(cell)? != KIND_CANVAS_PATTERN {
            return Err(self.type_error("Illegal invocation"));
        }
        let mut matrix = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
        if !self.is_undefined(transform) && !self.is_null(transform) {
            if !self.is_object(transform)? {
                return Err(self.type_error("DOMMatrix2DInit must be an object"));
            }
            let fields = [
                ("a", 1.0),
                ("b", 0.0),
                ("c", 0.0),
                ("d", 1.0),
                ("e", 0.0),
                ("f", 0.0),
            ];
            for (index, (name, default)) in fields.iter().enumerate() {
                let value = self.get_str(transform, name)?;
                let number = if self.is_undefined(value) {
                    *default
                } else {
                    self.to_number(value)?
                };
                matrix[index] = number;
            }
            if !matrix.iter().all(|v| v.is_finite()) {
                return Ok(Val::undef());
            }
        }
        let array = self.new_array()?;
        for (index, value) in matrix.iter().enumerate() {
            let idx = u32::try_from(index).unwrap_or(u32::MAX);
            self.create_data_index(array, idx, Val::number(*value))?;
        }
        self.set_length(array, 6.0)?;
        self.def_val(
            cell,
            &PKey::Str(KEY_PATTERN_TRANSFORM.into()),
            array,
            true,
            false,
            true,
        )?;
        Ok(Val::undef())
    }

    /// Resolves a `CanvasImageSource` union argument to a host canvas element
    /// handle. Returns `Ok(None)` for a source type without canvas pixels.
    fn canvas_image_source_element(&mut self, value: Val<'gc>) -> Result<Option<u64>, Fail<'gc>> {
        let Some(cell) = value.cell else {
            return Err(self.type_error("parameter 1 is not a CanvasImageSource"));
        };
        match self.kind(cell)? {
            KIND_DOM_NODE => {
                let handle = self.dom_cell_handle(cell)?;
                let node_type = self.dom_host_call(|host| host.node_type(handle))?;
                if node_type != 1 {
                    return Err(self.type_error("parameter 1 is not a CanvasImageSource"));
                }
                let local = self.dom_host_call(|host| host.local_name(handle))?;
                let ns = self.dom_host_call(|host| host.namespace_uri(handle))?;
                if ns.as_deref() == Some(HTML_NAMESPACE) && local == "canvas" {
                    Ok(Some(handle))
                } else if matches!(local.as_str(), "img" | "video") {
                    Ok(None)
                } else {
                    Err(self.type_error("parameter 1 is not a CanvasImageSource"))
                }
            }
            KIND_OFFSCREEN_CANVAS | KIND_IMAGE_BITMAP => {
                let text = self.scope.get(cell).map_err(fail_gc)?.text.clone();
                Ok(text.parse::<u64>().ok())
            }
            _ => Err(self.type_error("parameter 1 is not a CanvasImageSource")),
        }
    }

    fn canvas_is_point_in_path(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
        stroke: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.context_cell(this)?;
        let element = self.context_element(cell)?;
        let first = args.first().copied().unwrap_or_else(Val::undef);
        let path_key = self.path2d_key(first)?;
        if path_key.is_some() && args.len() < 3 {
            return Err(self.type_error(&format!(
                "3 arguments required, but only {} present",
                args.len()
            )));
        }
        let (x_val, y_val, rule_val) = if path_key.is_some() {
            (
                args.get(1).copied().unwrap_or_else(Val::undef),
                args.get(2).copied().unwrap_or_else(Val::undef),
                args.get(3).copied().unwrap_or_else(Val::undef),
            )
        } else {
            (
                first,
                args.get(1).copied().unwrap_or_else(Val::undef),
                args.get(2).copied().unwrap_or_else(Val::undef),
            )
        };
        let x = self.to_number(x_val)?;
        let y = self.to_number(y_val)?;
        if !x.is_finite() || !y.is_finite() {
            return Ok(Val::bool(false));
        }
        let even_odd = if self.is_undefined(rule_val) {
            false
        } else {
            self.to_string(rule_val)? == "evenodd"
        };
        let (ctm, current_path) = {
            let st = self.c2d_state(element);
            (
                st.current.transform,
                if path_key.is_none() {
                    st.path.clone()
                } else {
                    Vec::new()
                },
            )
        };
        let commands = match path_key {
            Some(key) => self
                .canvas2d
                .get(&key)
                .map(|p| transform_path_ops(&p.path, ctm))
                .unwrap_or_default(),
            None => current_path,
        };
        // The query point is in canvas coordinate space unaffected by the
        // current transform; the current path was transformed when built and a
        // Path2D is transformed by the current matrix here.
        let point = [x, y];
        if commands.is_empty() {
            return Ok(Val::bool(false));
        }
        if stroke {
            let [a, b, c, d, _, _] = ctm;
            let scale = f64::midpoint((a * a + b * b).sqrt(), (c * c + d * d).sqrt());
            let half = (self.c2d_state(element).current.line_width * scale.max(1e-6)) * 0.5;
            Ok(Val::bool(point_in_stroke(
                point[0], point[1], &commands, half,
            )))
        } else {
            Ok(Val::bool(point_in_path(
                point[0], point[1], &commands, even_odd,
            )))
        }
    }

    fn canvas_draw_focus_if_needed(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.context_cell(this)?;
        let element = self.context_element(cell)?;
        let first = args.first().copied().unwrap_or_else(Val::undef);
        let path_key = self.path2d_key(first)?;
        let element_arg = if path_key.is_some() {
            args.get(1).copied().unwrap_or_else(Val::undef)
        } else {
            first
        };
        if self.is_undefined(element_arg) {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        let target = self.dom_node_argument(element_arg)?;
        let node_type = self.dom_host_call(|host| host.node_type(target))?;
        if node_type != 1 {
            return Err(self.type_error("parameter is not of type 'Element'"));
        }
        let focused = self.dom_host_call(|host| host.focused_element())?;
        let Some(focused) = focused else {
            return Ok(Val::undef());
        };
        let contains = self.dom_host_call(|host| host.contains(target, focused))?;
        if !contains {
            return Ok(Val::undef());
        }
        let (ctm, current_path) = {
            let st = self.c2d_state(element);
            (
                st.current.transform,
                if path_key.is_none() {
                    st.path.clone()
                } else {
                    Vec::new()
                },
            )
        };
        let commands = match path_key {
            Some(key) => self
                .canvas2d
                .get(&key)
                .map(|p| transform_path_ops(&p.path, ctm))
                .unwrap_or_default(),
            None => current_path,
        };
        if commands.is_empty() {
            return Ok(Val::undef());
        }
        let bitmap_width = self.bitmap_axis(element, "width", DEFAULT_WIDTH)?;
        let bitmap_height = self.bitmap_axis(element, "height", DEFAULT_HEIGHT)?;
        let [a, b, c, d, _, _] = ctm;
        let scale = f64::midpoint((a * a + b * b).sqrt(), (c * c + d * d).sqrt());
        let stroke = CanvasStroke {
            width: scale.max(1.0),
            cap: CanvasLineCap::Butt,
            join: CanvasLineJoin::Miter,
            miter_limit: 10.0,
        };
        let display_p3 = self.context_is_display_p3(cell)?;
        let color = resolve_fill("black", display_p3);
        self.dom_host_call(|host| {
            host.canvas_stroke_path(
                element,
                &CanvasPathPaint {
                    bitmap_width,
                    bitmap_height,
                    display_p3,
                    commands: &commands,
                    color,
                    alpha: 1.0,
                    blend: CanvasBlend::SourceOver,
                    even_odd: false,
                },
                stroke,
            )
        })?;
        Ok(Val::undef())
    }

    fn text_metrics_value(&mut self, this: Val<'gc>, id: u32) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.kind(cell)? != KIND_TEXT_METRICS {
            return Err(self.type_error("Illegal invocation"));
        }
        let key = match id {
            N_TEXT_METRICS_WIDTH => "\0width",
            N_TEXT_METRICS_ACTUAL_LEFT => "\0actualBoundingBoxLeft",
            N_TEXT_METRICS_ACTUAL_RIGHT => "\0actualBoundingBoxRight",
            N_TEXT_METRICS_FONT_ASCENT => "\0fontBoundingBoxAscent",
            N_TEXT_METRICS_FONT_DESCENT => "\0fontBoundingBoxDescent",
            N_TEXT_METRICS_ACTUAL_ASCENT => "\0actualBoundingBoxAscent",
            N_TEXT_METRICS_ACTUAL_DESCENT => "\0actualBoundingBoxDescent",
            N_TEXT_METRICS_EM_ASCENT => "\0emHeightAscent",
            N_TEXT_METRICS_EM_DESCENT => "\0emHeightDescent",
            N_TEXT_METRICS_HANGING => "\0hangingBaseline",
            N_TEXT_METRICS_ALPHABETIC => "\0alphabeticBaseline",
            N_TEXT_METRICS_IDEOGRAPHIC => "\0ideographicBaseline",
            _ => return Ok(Val::number(0.0)),
        };
        let value = self.get_str(Val::from_cell(cell), key)?;
        if self.is_undefined(value) {
            Ok(Val::number(0.0))
        } else {
            let number = self.to_number(value)?;
            Ok(Val::number(number))
        }
    }

    fn image_data_attribute(&mut self, this: Val<'gc>, id: u32) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        let proto = self
            .scope
            .read_field(cell, |cell_ref| &cell_ref.proto)
            .map_err(fail_gc)?;
        let expected = self.canvas_proto(IMAGE_DATA_PROTO_KEY)?;
        if proto != Some(expected) {
            return Err(self.type_error("Illegal invocation"));
        }
        let key = match id {
            N_IMAGE_DATA_WIDTH => "width",
            N_IMAGE_DATA_HEIGHT => "height",
            N_IMAGE_DATA_DATA => "data",
            N_IMAGE_DATA_PIXEL_FORMAT => "pixelFormat",
            N_IMAGE_DATA_COLOR_SPACE => "colorSpace",
            _ => return Ok(Val::undef()),
        };
        let value = self.get_str(this, key)?;
        if !self.is_undefined(value) {
            return Ok(value);
        }
        match id {
            N_IMAGE_DATA_WIDTH | N_IMAGE_DATA_HEIGHT => Ok(Val::number(0.0)),
            N_IMAGE_DATA_DATA => Ok(Val::undef()),
            N_IMAGE_DATA_PIXEL_FORMAT => self.new_string("rgba-unorm8"),
            N_IMAGE_DATA_COLOR_SPACE => self.new_string("srgb"),
            _ => Ok(Val::undef()),
        }
    }
}

fn parse_font_size(font: &str) -> f64 {
    let lower = font.to_ascii_lowercase();
    let Some(px) = lower.find("px") else {
        return 10.0;
    };
    let bytes = lower.as_bytes();
    let mut end = px;
    while end > 0 && bytes[end - 1].is_ascii_whitespace() {
        end -= 1;
    }
    let mut start = end;
    while start > 0 && (bytes[start - 1].is_ascii_digit() || bytes[start - 1] == b'.') {
        start -= 1;
    }
    let Ok(size) = lower[start..end].parse::<f64>() else {
        return 10.0;
    };
    if size.is_finite() && size > 0.0 {
        size
    } else {
        10.0
    }
}

fn flatten_path(commands: &[CanvasPathOp]) -> Vec<Vec<[f64; 2]>> {
    let mut polygons: Vec<Vec<[f64; 2]>> = Vec::new();
    let mut current: Vec<[f64; 2]> = Vec::new();
    let mut cursor = [0.0, 0.0];
    let mut start = [0.0, 0.0];
    let steps = 16usize;
    for op in commands {
        match *op {
            CanvasPathOp::MoveTo { x, y } => {
                if !current.is_empty() {
                    polygons.push(std::mem::take(&mut current));
                }
                current.push([x, y]);
                cursor = [x, y];
                start = [x, y];
            }
            CanvasPathOp::LineTo { x, y } => {
                if current.is_empty() {
                    current.push(cursor);
                    start = cursor;
                }
                current.push([x, y]);
                cursor = [x, y];
            }
            CanvasPathOp::QuadTo { cx, cy, x, y } => {
                if current.is_empty() {
                    current.push(cursor);
                    start = cursor;
                }
                let p0 = cursor;
                for step in 1..=steps {
                    let t = step as f64 / steps as f64;
                    let u = 1.0 - t;
                    let px = u * u * p0[0] + 2.0 * u * t * cx + t * t * x;
                    let py = u * u * p0[1] + 2.0 * u * t * cy + t * t * y;
                    current.push([px, py]);
                }
                cursor = [x, y];
            }
            CanvasPathOp::CubicTo {
                c1x,
                c1y,
                c2x,
                c2y,
                x,
                y,
            } => {
                if current.is_empty() {
                    current.push(cursor);
                    start = cursor;
                }
                let p0 = cursor;
                for step in 1..=steps {
                    let t = step as f64 / steps as f64;
                    let u = 1.0 - t;
                    let px = u * u * u * p0[0]
                        + 3.0 * u * u * t * c1x
                        + 3.0 * u * t * t * c2x
                        + t * t * t * x;
                    let py = u * u * u * p0[1]
                        + 3.0 * u * u * t * c1y
                        + 3.0 * u * t * t * c2y
                        + t * t * t * y;
                    current.push([px, py]);
                }
                cursor = [x, y];
            }
            CanvasPathOp::Close => {
                if current.is_empty() {
                    current.push(cursor);
                    start = cursor;
                }
                if current.last().copied() != Some(start) {
                    current.push(start);
                }
                polygons.push(std::mem::take(&mut current));
                cursor = start;
            }
        }
    }
    if !current.is_empty() {
        polygons.push(current);
    }
    polygons
}

fn point_in_path(x: f64, y: f64, commands: &[CanvasPathOp], even_odd: bool) -> bool {
    let polygons = flatten_path(commands);
    let mut winding = 0i32;
    let mut crossings = 0u32;
    for polygon in polygons {
        let count = polygon.len();
        if count < 2 {
            continue;
        }
        for index in 0..count {
            let a = polygon[index];
            let b = polygon[(index + 1) % count];
            if (a[1] > y) != (b[1] > y) {
                let t = (y - a[1]) / (b[1] - a[1]);
                let cross_x = a[0] + t * (b[0] - a[0]);
                if x < cross_x {
                    crossings = crossings.wrapping_add(1);
                }
            }
            let left = (b[0] - a[0]) * (y - a[1]) - (x - a[0]) * (b[1] - a[1]);
            if a[1] <= y {
                if b[1] > y && left > 0.0 {
                    winding += 1;
                }
            } else if b[1] <= y && left < 0.0 {
                winding -= 1;
            }
        }
    }
    if even_odd {
        crossings % 2 == 1
    } else {
        winding != 0
    }
}

fn point_in_stroke(x: f64, y: f64, commands: &[CanvasPathOp], half_width: f64) -> bool {
    let polygons = flatten_path(commands);
    let limit = half_width * half_width;
    for polygon in polygons {
        if polygon.len() == 1 {
            let p = polygon[0];
            let dx = x - p[0];
            let dy = y - p[1];
            if dx * dx + dy * dy <= limit {
                return true;
            }
            continue;
        }
        for pair in polygon.windows(2) {
            let a = pair[0];
            let b = pair[1];
            let dx = b[0] - a[0];
            let dy = b[1] - a[1];
            let len2 = dx * dx + dy * dy;
            let t = if len2 <= 1e-18 {
                0.0
            } else {
                (((x - a[0]) * dx + (y - a[1]) * dy) / len2).clamp(0.0, 1.0)
            };
            let px = a[0] + t * dx;
            let py = a[1] + t * dy;
            let ex = x - px;
            let ey = y - py;
            if ex * ex + ey * ey <= limit {
                return true;
            }
        }
    }
    false
}

// --- PNG encoding for canvas.toDataURL / toBlob / OffscreenCanvas.convertToBlob ---

fn png_crc32(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            if crc & 1 != 0 {
                crc = (crc >> 1) ^ 0xedb8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    !crc
}

fn png_adler32(data: &[u8]) -> u32 {
    let mut a = 1u32;
    let mut b = 0u32;
    for &byte in data {
        a = (a + u32::from(byte)) % 65521;
        b = (b + a) % 65521;
    }
    (b << 16) | a
}

fn png_chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(12 + data.len());
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let mut crc_data = Vec::with_capacity(4 + data.len());
    crc_data.extend_from_slice(kind);
    crc_data.extend_from_slice(data);
    out.extend_from_slice(&png_crc32(&crc_data).to_be_bytes());
    out
}

fn encode_png_rgba(width: u32, height: u32, rgba: &[u8]) -> Vec<u8> {
    let mut raw = Vec::with_capacity(
        usize::try_from(height).unwrap_or(0).saturating_mul(
            usize::try_from(width)
                .unwrap_or(0)
                .saturating_mul(4)
                .saturating_add(1),
        ),
    );
    let stride = usize::try_from(width).unwrap_or(0).saturating_mul(4);
    for row in 0..usize::try_from(height).unwrap_or(0) {
        raw.push(0);
        let start = row.saturating_mul(stride);
        let end = start.saturating_add(stride);
        if let Some(slice) = rgba.get(start..end) {
            raw.extend_from_slice(slice);
        } else {
            raw.resize(raw.len().saturating_add(stride), 0);
        }
    }
    let mut zlib = Vec::with_capacity(raw.len() + 7 + raw.len() / 65535 * 5);
    zlib.push(0x78);
    zlib.push(0x01);
    let mut offset = 0usize;
    loop {
        let remaining = raw.len().saturating_sub(offset);
        let chunk_len = remaining.min(65_535);
        let last = offset + chunk_len >= raw.len();
        zlib.push(u8::from(last));
        let len = u16::try_from(chunk_len).unwrap_or(u16::MAX);
        zlib.extend_from_slice(&len.to_le_bytes());
        zlib.extend_from_slice(&(!len).to_le_bytes());
        zlib.extend_from_slice(&raw[offset..offset + chunk_len]);
        offset += chunk_len;
        if last {
            break;
        }
    }
    zlib.extend_from_slice(&png_adler32(&raw).to_be_bytes());

    let mut out = Vec::new();
    out.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]);
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    out.extend_from_slice(&png_chunk(b"IHDR", &ihdr));
    out.extend_from_slice(&png_chunk(b"IDAT", &zlib));
    out.extend_from_slice(&png_chunk(b"IEND", &[]));
    out
}

impl<'gc> Interp<'gc> {
    fn canvas_hidden_element(&mut self) -> Result<u64, Fail<'gc>> {
        let document = self.dom_host_call(|host| Ok(host.handle_of_document()))?;
        self.dom_host_call(|host| host.create_element_in(document, "canvas"))
    }

    fn encode_canvas_element_png(&mut self, element: u64) -> Result<Option<Vec<u8>>, Fail<'gc>> {
        let width = self.bitmap_axis(element, "width", DEFAULT_WIDTH)?;
        let height = self.bitmap_axis(element, "height", DEFAULT_HEIGHT)?;
        if width == 0 || height == 0 {
            return Ok(None);
        }
        let (_, rgba) = self.dom_host_call(|host| {
            host.canvas_read_pixels(element, width, height, 0, 0, width, height)
        })?;
        Ok(Some(encode_png_rgba(width, height, &rgba)))
    }

    fn offscreen_element(&mut self, this: Val<'gc>) -> Result<(Gc<'gc, JsCell>, u64), Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.kind(cell)? != KIND_OFFSCREEN_CANVAS {
            return Err(self.type_error("Illegal invocation"));
        }
        let text = self.scope.get(cell).map_err(fail_gc)?.text.clone();
        let element = text
            .parse::<u64>()
            .map_err(|_| host("OffscreenCanvas holds a corrupt canvas handle"))?;
        Ok((cell, element))
    }

    fn offscreen_wrapper_for_element(&mut self, element: u64) -> Result<Val<'gc>, Fail<'gc>> {
        let cache = self.dom_cache_value()?;
        let key = format!("osc{element}");
        let cached = self.get_str(cache, &key)?;
        if self.is_undefined(cached) {
            return Err(host("OffscreenCanvas wrapper is missing"));
        }
        Ok(cached)
    }

    fn allocate_offscreen_wrapper(&mut self, element: u64) -> Result<Val<'gc>, Fail<'gc>> {
        let proto = self.canvas_proto(OFFSCREEN_CANVAS_PROTO_KEY)?;
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_OFFSCREEN_CANVAS);
            cell.proto = token.field(proto);
            cell.text = element.to_string();
            cell
        })?;
        let value = Val::from_cell(cell);
        let cache = self.dom_cache_value()?;
        self.set_str(cache, &format!("osc{element}"), value, true)?;
        Ok(value)
    }

    fn allocate_image_bitmap(&mut self, element: u64) -> Result<Val<'gc>, Fail<'gc>> {
        let proto = self.canvas_proto(IMAGE_BITMAP_PROTO_KEY)?;
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_IMAGE_BITMAP);
            cell.proto = token.field(proto);
            cell.text = element.to_string();
            cell
        })?;
        Ok(Val::from_cell(cell))
    }

    fn image_bitmap_element(&mut self, this: Val<'gc>) -> Result<u64, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.kind(cell)? != KIND_IMAGE_BITMAP {
            return Err(self.type_error("Illegal invocation"));
        }
        let text = self.scope.get(cell).map_err(fail_gc)?.text.clone();
        text.parse::<u64>()
            .map_err(|_| host("ImageBitmap holds a corrupt canvas handle"))
    }

    fn enforce_range_ull(&mut self, value: Val<'gc>) -> Result<u64, Fail<'gc>> {
        let number = self.to_number(value)?;
        if !number.is_finite() || number < 0.0 || number > 18_446_744_073_709_551_615.0 {
            return Err(self.type_error("Value is outside the 'unsigned long long' range"));
        }
        let truncated = number.trunc();
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        Ok(truncated as u64)
    }

    fn offscreen_canvas_constructor(
        &mut self,
        args: &[Val<'gc>],
        new_target: Val<'gc>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !construct {
            return Err(self.type_error("Constructor OffscreenCanvas requires 'new'"));
        }
        if args.len() < 2 {
            return Err(self.type_error("2 arguments required, but only 1 present"));
        }
        let width = self.enforce_range_ull(args[0])?;
        let height = self.enforce_range_ull(args[1])?;
        let element = self.canvas_hidden_element()?;
        self.dom_host_call(|host| host.set_attribute(element, "width", &width.to_string()))?;
        self.dom_host_call(|host| host.set_attribute(element, "height", &height.to_string()))?;
        let value = self.allocate_offscreen_wrapper(element)?;
        apply_new_target(self, value, new_target)
    }

    fn offscreen_dimension(&mut self, this: Val<'gc>, name: &str) -> Result<Val<'gc>, Fail<'gc>> {
        let (_, element) = self.offscreen_element(this)?;
        let raw = self.dom_host_call(|host| host.get_attribute(element, name))?;
        let value = reflected_unsigned(
            raw.as_deref(),
            if name == "width" {
                DEFAULT_WIDTH
            } else {
                DEFAULT_HEIGHT
            },
        );
        Ok(Val::number(f64::from(value)))
    }

    fn offscreen_set_dimension(
        &mut self,
        this: Val<'gc>,
        name: &str,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let (_, element) = self.offscreen_element(this)?;
        let length = self.enforce_range_ull(value)?;
        self.dom_host_call(|host| host.set_attribute(element, name, &length.to_string()))?;
        let _ = self.dom_host_call(|host| host.canvas_clear(element));
        self.reset_fill_style(element)?;
        Ok(Val::undef())
    }

    fn offscreen_get_context(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let (_, element) = self.offscreen_element(this)?;
        if args.is_empty() {
            return Err(self.type_error("getContext requires a context type"));
        }
        let context_type = self.to_string(args[0])?;
        if !matches!(context_type.as_str(), "2d" | "bitmaprenderer") {
            return Ok(Val::null());
        }
        let cache = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_CACHE_ROOT)
            .map_err(fail_gc)?;
        let cache_val = Val::from_cell(cache);
        let mode_key = format!("cmode{element}");
        let existing_mode = self.get_str(cache_val, &mode_key)?;
        if !self.is_undefined(existing_mode) {
            let existing = self.to_string(existing_mode)?;
            if existing != context_type {
                return Ok(Val::null());
            }
        }
        let cache_key = format!("c{context_type}{element}");
        let cached = self.get_str(cache_val, &cache_key)?;
        if !self.is_undefined(cached) {
            return Ok(cached);
        }
        if context_type == "2d" {
            let requested_p3 = self.parse_color_space_settings(args.get(1).copied(), false)?;
            let proto = self.canvas_proto(OFFSCREEN_CONTEXT_PROTO_KEY)?;
            let space_id = if requested_p3 {
                SPACE_DISPLAY_P3
            } else {
                SPACE_SRGB
            };
            let cell = self.alloc_with(|token| {
                let mut cell = JsCell::blank(KIND_CANVAS_CONTEXT);
                cell.proto = token.field(proto);
                cell.primitive_id = space_id | OFFSCREEN_CONTEXT_FLAG;
                cell.text = element.to_string();
                DEFAULT_FILL.clone_into(&mut cell.name);
                cell
            })?;
            let value = Val::from_cell(cell);
            let mode_val = self.new_string("2d")?;
            self.def_val(
                cache,
                &PKey::Str(mode_key.into()),
                mode_val,
                true,
                false,
                true,
            )?;
            self.def_val(
                cache,
                &PKey::Str(cache_key.into()),
                value,
                true,
                false,
                true,
            )?;
            return Ok(value);
        }
        let proto = self.canvas_proto(BITMAP_RENDERER_PROTO_KEY)?;
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_CANVAS_CONTEXT);
            cell.proto = token.field(proto);
            cell.primitive_id = BITMAP_RENDERER_FLAG | OFFSCREEN_CONTEXT_FLAG;
            cell.text = element.to_string();
            cell
        })?;
        let value = Val::from_cell(cell);
        let mode_val = self.new_string(context_type.as_str())?;
        self.def_val(
            cache,
            &PKey::Str(mode_key.into()),
            mode_val,
            true,
            false,
            true,
        )?;
        self.def_val(
            cache,
            &PKey::Str(cache_key.into()),
            value,
            true,
            false,
            true,
        )?;
        Ok(value)
    }

    fn offscreen_transfer_to_image_bitmap(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let (_, source) = self.offscreen_element(this)?;
        let width = self.bitmap_axis(source, "width", DEFAULT_WIDTH)?;
        let height = self.bitmap_axis(source, "height", DEFAULT_HEIGHT)?;
        let target = self.canvas_hidden_element()?;
        self.dom_host_call(|host| host.set_attribute(target, "width", &width.to_string()))?;
        self.dom_host_call(|host| host.set_attribute(target, "height", &height.to_string()))?;
        if width > 0 && height > 0 {
            let (space, rgba) = self.dom_host_call(|host| {
                host.canvas_read_pixels(source, width, height, 0, 0, width, height)
            })?;
            let display_p3 = space.unwrap_or(false);
            self.dom_host_call(|host| {
                host.canvas_put_pixels(
                    target,
                    crate::CanvasPut {
                        bitmap_width: width,
                        bitmap_height: height,
                        display_p3,
                        dx: 0,
                        dy: 0,
                        width,
                        height,
                        rgba: &rgba,
                    },
                )
            })?;
        }
        let _ = self.dom_host_call(|host| host.canvas_clear(source));
        self.allocate_image_bitmap(target)
    }

    fn offscreen_convert_to_blob(
        &mut self,
        this: Val<'gc>,
        options: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let (_, element) = self.offscreen_element(this)?;
        if !self.is_undefined(options) && !self.is_null(options) && !self.is_object(options)? {
            return Err(self.type_error("ImageEncodeOptions must be an object"));
        }
        let bytes: Vec<u8> = self.encode_canvas_element_png(element)?.unwrap_or_default();
        let blob = self.alloc_blob_object(bytes, "image/png")?;
        let promise = self.new_async_promise()?;
        self.async_resolve_result(promise, blob)?;
        Ok(Val::from_cell(promise))
    }

    fn offscreen_event_handler(
        &mut self,
        this: Val<'gc>,
        lost: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let (cell, _) = self.offscreen_element(this)?;
        let key = if lost {
            "\0oncontextlost"
        } else {
            "\0oncontextrestored"
        };
        let value = self.get_str(Val::from_cell(cell), key)?;
        if self.is_undefined(value) || !self.is_callable(value)? {
            Ok(Val::null())
        } else {
            Ok(value)
        }
    }

    fn offscreen_set_event_handler(
        &mut self,
        this: Val<'gc>,
        lost: bool,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let (cell, _) = self.offscreen_element(this)?;
        let key = if lost {
            "\0oncontextlost"
        } else {
            "\0oncontextrestored"
        };
        let stored = if self.is_callable(value)? {
            value
        } else {
            Val::null()
        };
        self.def_val(cell, &PKey::Str(key.into()), stored, true, false, true)?;
        Ok(Val::undef())
    }

    fn image_bitmap_dimension(
        &mut self,
        this: Val<'gc>,
        name: &str,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.image_bitmap_element(this)?;
        let raw = self.dom_host_call(|host| host.get_attribute(element, name))?;
        let value = reflected_unsigned(raw.as_deref(), 0);
        Ok(Val::number(f64::from(value)))
    }

    fn image_bitmap_close(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.image_bitmap_element(this)?;
        let _ = self.dom_host_call(|host| host.canvas_clear(element));
        self.dom_host_call(|host| host.set_attribute(element, "width", "0"))?;
        self.dom_host_call(|host| host.set_attribute(element, "height", "0"))?;
        Ok(Val::undef())
    }

    fn bitmap_renderer_context_cell(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.kind(cell)? != KIND_CANVAS_CONTEXT {
            return Err(self.type_error("Illegal invocation"));
        }
        if self.scope.get(cell).map_err(fail_gc)?.primitive_id & BITMAP_RENDERER_FLAG == 0 {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(cell)
    }

    fn bitmap_renderer_canvas(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.bitmap_renderer_context_cell(this)?;
        let element = self.context_element(cell)?;
        if self.context_is_offscreen(cell)? {
            self.offscreen_wrapper_for_element(element)
        } else {
            self.dom_wrap(element)
        }
    }

    fn bitmap_renderer_transfer_from_image_bitmap(
        &mut self,
        this: Val<'gc>,
        bitmap: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.bitmap_renderer_context_cell(this)?;
        let target = self.context_element(cell)?;
        if self.is_null(bitmap) || self.is_undefined(bitmap) {
            let _ = self.dom_host_call(|host| host.canvas_clear(target));
            return Ok(Val::undef());
        }
        let source = self.image_bitmap_element(bitmap)?;
        let width = self.bitmap_axis(source, "width", 0)?;
        let height = self.bitmap_axis(source, "height", 0)?;
        if width == 0 || height == 0 {
            let _ = self.dom_host_call(|host| host.canvas_clear(target));
            return Ok(Val::undef());
        }
        let (space, rgba) = self.dom_host_call(|host| {
            host.canvas_read_pixels(source, width, height, 0, 0, width, height)
        })?;
        let display_p3 = space.unwrap_or(false);
        self.dom_host_call(|host| host.set_attribute(target, "width", &width.to_string()))?;
        self.dom_host_call(|host| host.set_attribute(target, "height", &height.to_string()))?;
        let _ = self.dom_host_call(|host| host.canvas_clear(target));
        self.dom_host_call(|host| {
            host.canvas_put_pixels(
                target,
                crate::CanvasPut {
                    bitmap_width: width,
                    bitmap_height: height,
                    display_p3,
                    dx: 0,
                    dy: 0,
                    width,
                    height,
                    rgba: &rgba,
                },
            )
        })?;
        let _ = self.dom_host_call(|host| host.canvas_clear(source));
        self.dom_host_call(|host| host.set_attribute(source, "width", "0"))?;
        self.dom_host_call(|host| host.set_attribute(source, "height", "0"))?;
        Ok(Val::undef())
    }

    fn canvas_to_data_url(
        &mut self,
        this: Val<'gc>,
        kind: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.canvas_element(this)?;
        let kind = if self.is_undefined(kind) {
            "image/png".to_owned()
        } else {
            self.to_string(kind)?.to_ascii_lowercase()
        };
        if kind != "image/png" {
            return self.new_string("data:,");
        }
        let Some(bytes) = self.encode_canvas_element_png(element)? else {
            return self.new_string("data:,");
        };
        let encoded = self.base64_encode(&bytes, false);
        self.new_string(&format!("data:image/png;base64,{encoded}"))
    }

    fn canvas_to_blob(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
        callback: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.canvas_element(this)?;
        if args.is_empty() || !self.is_callable(callback)? {
            return Err(self.type_error("callback is not callable"));
        }
        let kind = if args.len() < 2 || self.is_undefined(args[1]) {
            "image/png".to_owned()
        } else {
            self.to_string(args[1])?.to_ascii_lowercase()
        };
        let result = if kind == "image/png" {
            match self.encode_canvas_element_png(element)? {
                Some(bytes) => Some(self.alloc_blob_object(bytes, "image/png")?),
                None => None,
            }
        } else {
            None
        };
        let value = result.unwrap_or_else(Val::null);
        self.queue_event_loop_task(callback, &[value])?;
        Ok(Val::undef())
    }

    fn canvas_transfer_control_to_offscreen(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.canvas_element(this)?;
        let cache = self.dom_cache_value()?;
        let transferred_key = format!("canvasTransferred{element}");
        let already = self.get_str(cache, &transferred_key)?;
        if self.to_boolean(already)? {
            return Err(self.dom_exception(
                "InvalidStateError",
                "the canvas control has already been transferred to an OffscreenCanvas",
            ));
        }
        let mode = self.get_str(cache, &format!("cmode{element}"))?;
        if !self.is_undefined(mode) {
            return Err(self.dom_exception(
                "InvalidStateError",
                "the canvas already has a rendering context",
            ));
        }
        let width = self.bitmap_axis(element, "width", DEFAULT_WIDTH)?;
        let height = self.bitmap_axis(element, "height", DEFAULT_HEIGHT)?;
        let offscreen_element = self.canvas_hidden_element()?;
        self.dom_host_call(|host| {
            host.set_attribute(offscreen_element, "width", &width.to_string())
        })?;
        self.dom_host_call(|host| {
            host.set_attribute(offscreen_element, "height", &height.to_string())
        })?;
        if width > 0 && height > 0 {
            let (space, rgba) = self.dom_host_call(|host| {
                host.canvas_read_pixels(element, width, height, 0, 0, width, height)
            })?;
            let display_p3 = space.unwrap_or(false);
            self.dom_host_call(|host| {
                host.canvas_put_pixels(
                    offscreen_element,
                    crate::CanvasPut {
                        bitmap_width: width,
                        bitmap_height: height,
                        display_p3,
                        dx: 0,
                        dy: 0,
                        width,
                        height,
                        rgba: &rgba,
                    },
                )
            })?;
        }
        let _ = self.dom_host_call(|host| host.canvas_clear(element));
        self.set_str(cache, &transferred_key, Val::bool(true), true)?;
        self.allocate_offscreen_wrapper(offscreen_element)
    }
}

/// Installs the full `CanvasRenderingContext2D` / `OffscreenCanvasRenderingContext2D`
/// prototype member set (WHATWG HTML canvas 2D context).
#[allow(clippy::too_many_arguments)]
pub(crate) fn install_context_members<'gc>(
    scope: &mut GcScope<'gc>,
    proto: Gc<'gc, JsCell>,
    brand: &str,
    object_proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
) -> Result<(), GcError> {
    def_dom_accessor(
        scope,
        proto,
        "canvas",
        N_CANVAS_CANVAS,
        None,
        function_proto,
    )?;
    for (name, getter, setter) in [
        ("fillStyle", N_CANVAS_FILL_STYLE, N_CANVAS_FILL_STYLE_SET),
        (
            "strokeStyle",
            N_CANVAS_STROKE_STYLE,
            N_CANVAS_STROKE_STYLE_SET,
        ),
        ("lineWidth", N_CANVAS_LINE_WIDTH, N_CANVAS_LINE_WIDTH_SET),
        ("lineCap", N_CANVAS_LINE_CAP, N_CANVAS_LINE_CAP_SET),
        ("lineJoin", N_CANVAS_LINE_JOIN, N_CANVAS_LINE_JOIN_SET),
        ("miterLimit", N_CANVAS_MITER_LIMIT, N_CANVAS_MITER_LIMIT_SET),
        (
            "globalAlpha",
            N_CANVAS_GLOBAL_ALPHA,
            N_CANVAS_GLOBAL_ALPHA_SET,
        ),
        (
            "globalCompositeOperation",
            N_CANVAS_COMPOSITE_OP,
            N_CANVAS_COMPOSITE_OP_SET,
        ),
        (
            "imageSmoothingEnabled",
            N_CANVAS_IMAGE_SMOOTHING_ENABLED,
            N_CANVAS_IMAGE_SMOOTHING_ENABLED_SET,
        ),
        (
            "imageSmoothingQuality",
            N_CANVAS_IMAGE_SMOOTHING_QUALITY,
            N_CANVAS_IMAGE_SMOOTHING_QUALITY_SET,
        ),
        ("filter", N_CANVAS_FILTER, N_CANVAS_FILTER_SET),
        ("shadowBlur", N_CANVAS_SHADOW_BLUR, N_CANVAS_SHADOW_BLUR_SET),
        (
            "shadowColor",
            N_CANVAS_SHADOW_COLOR,
            N_CANVAS_SHADOW_COLOR_SET,
        ),
        (
            "shadowOffsetX",
            N_CANVAS_SHADOW_OFFSET_X,
            N_CANVAS_SHADOW_OFFSET_X_SET,
        ),
        (
            "shadowOffsetY",
            N_CANVAS_SHADOW_OFFSET_Y,
            N_CANVAS_SHADOW_OFFSET_Y_SET,
        ),
        (
            "lineDashOffset",
            N_CANVAS_LINE_DASH_OFFSET,
            N_CANVAS_LINE_DASH_OFFSET_SET,
        ),
        ("lang", N_CANVAS_LANG, N_CANVAS_LANG_SET),
        ("font", N_CANVAS_FONT, N_CANVAS_FONT_SET),
        ("textAlign", N_CANVAS_TEXT_ALIGN, N_CANVAS_TEXT_ALIGN_SET),
        (
            "textBaseline",
            N_CANVAS_TEXT_BASELINE,
            N_CANVAS_TEXT_BASELINE_SET,
        ),
        ("direction", N_CANVAS_DIRECTION, N_CANVAS_DIRECTION_SET),
        (
            "letterSpacing",
            N_CANVAS_LETTER_SPACING,
            N_CANVAS_LETTER_SPACING_SET,
        ),
        (
            "fontKerning",
            N_CANVAS_FONT_KERNING,
            N_CANVAS_FONT_KERNING_SET,
        ),
        (
            "fontStretch",
            N_CANVAS_FONT_STRETCH,
            N_CANVAS_FONT_STRETCH_SET,
        ),
        (
            "fontVariantCaps",
            N_CANVAS_FONT_VARIANT_CAPS,
            N_CANVAS_FONT_VARIANT_CAPS_SET,
        ),
        (
            "textRendering",
            N_CANVAS_TEXT_RENDERING,
            N_CANVAS_TEXT_RENDERING_SET,
        ),
        (
            "wordSpacing",
            N_CANVAS_WORD_SPACING,
            N_CANVAS_WORD_SPACING_SET,
        ),
    ] {
        def_dom_accessor(scope, proto, name, getter, Some(setter), function_proto)?;
    }
    install_enumerable(
        scope,
        proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "save",
                id: N_CANVAS_SAVE,
                length: 0,
            },
            Method {
                name: "restore",
                id: N_CANVAS_RESTORE,
                length: 0,
            },
            Method {
                name: "reset",
                id: N_CANVAS_RESET,
                length: 0,
            },
            Method {
                name: "isContextLost",
                id: N_CANVAS_IS_CONTEXT_LOST,
                length: 0,
            },
            Method {
                name: "scale",
                id: N_CANVAS_SCALE,
                length: 2,
            },
            Method {
                name: "rotate",
                id: N_CANVAS_ROTATE,
                length: 1,
            },
            Method {
                name: "translate",
                id: N_CANVAS_TRANSLATE,
                length: 2,
            },
            Method {
                name: "transform",
                id: N_CANVAS_TRANSFORM,
                length: 6,
            },
            Method {
                name: "setTransform",
                id: N_CANVAS_SET_TRANSFORM,
                length: 0,
            },
            Method {
                name: "resetTransform",
                id: N_CANVAS_RESET_TRANSFORM,
                length: 0,
            },
            Method {
                name: "getTransform",
                id: N_CANVAS_GET_TRANSFORM,
                length: 0,
            },
            Method {
                name: "beginPath",
                id: N_CANVAS_BEGIN_PATH,
                length: 0,
            },
            Method {
                name: "closePath",
                id: N_CANVAS_CLOSE_PATH,
                length: 0,
            },
            Method {
                name: "moveTo",
                id: N_CANVAS_MOVE_TO,
                length: 2,
            },
            Method {
                name: "lineTo",
                id: N_CANVAS_LINE_TO,
                length: 2,
            },
            Method {
                name: "quadraticCurveTo",
                id: N_CANVAS_QUAD_TO,
                length: 4,
            },
            Method {
                name: "bezierCurveTo",
                id: N_CANVAS_BEZIER_TO,
                length: 6,
            },
            Method {
                name: "arc",
                id: N_CANVAS_ARC,
                length: 5,
            },
            Method {
                name: "arcTo",
                id: N_CANVAS_ARC_TO,
                length: 5,
            },
            Method {
                name: "ellipse",
                id: N_CANVAS_ELLIPSE,
                length: 7,
            },
            Method {
                name: "rect",
                id: N_CANVAS_RECT,
                length: 4,
            },
            Method {
                name: "roundRect",
                id: N_CANVAS_ROUND_RECT,
                length: 4,
            },
            Method {
                name: "fill",
                id: N_CANVAS_FILL,
                length: 0,
            },
            Method {
                name: "stroke",
                id: N_CANVAS_STROKE,
                length: 0,
            },
            Method {
                name: "strokeRect",
                id: N_CANVAS_STROKE_RECT,
                length: 4,
            },
            Method {
                name: "clip",
                id: N_CANVAS_CLIP,
                length: 0,
            },
            Method {
                name: "fillRect",
                id: N_CANVAS_FILL_RECT,
                length: 4,
            },
            Method {
                name: "clearRect",
                id: N_CANVAS_CLEAR_RECT,
                length: 4,
            },
            Method {
                name: "createLinearGradient",
                id: N_CANVAS_CREATE_LINEAR_GRADIENT,
                length: 4,
            },
            Method {
                name: "createRadialGradient",
                id: N_CANVAS_CREATE_RADIAL_GRADIENT,
                length: 6,
            },
            Method {
                name: "createConicGradient",
                id: N_CANVAS_CREATE_CONIC_GRADIENT,
                length: 3,
            },
            Method {
                name: "createPattern",
                id: N_CANVAS_CREATE_PATTERN,
                length: 2,
            },
            Method {
                name: "isPointInPath",
                id: N_CANVAS_IS_POINT_IN_PATH,
                length: 2,
            },
            Method {
                name: "isPointInStroke",
                id: N_CANVAS_IS_POINT_IN_STROKE,
                length: 2,
            },
            Method {
                name: "drawFocusIfNeeded",
                id: N_CANVAS_DRAW_FOCUS_IF_NEEDED,
                length: 1,
            },
            Method {
                name: "drawImage",
                id: N_CANVAS_DRAW_IMAGE,
                length: 3,
            },
            Method {
                name: "setLineDash",
                id: N_CANVAS_SET_LINE_DASH,
                length: 1,
            },
            Method {
                name: "getLineDash",
                id: N_CANVAS_GET_LINE_DASH,
                length: 0,
            },
            Method {
                name: "fillText",
                id: N_CANVAS_FILL_TEXT,
                length: 3,
            },
            Method {
                name: "strokeText",
                id: N_CANVAS_STROKE_TEXT,
                length: 3,
            },
            Method {
                name: "measureText",
                id: N_CANVAS_MEASURE_TEXT,
                length: 1,
            },
            Method {
                name: "getContextAttributes",
                id: N_CANVAS_GET_CONTEXT_ATTRIBUTES,
                length: 0,
            },
            Method {
                name: "getImageData",
                id: N_CANVAS_GET_IMAGE_DATA,
                length: 4,
            },
            Method {
                name: "createImageData",
                id: N_CANVAS_CREATE_IMAGE_DATA,
                length: 1,
            },
            Method {
                name: "putImageData",
                id: N_CANVAS_PUT_IMAGE_DATA,
                length: 3,
            },
        ],
    )?;
    let _ = (brand, string_proto);
    Ok(())
}

/// Installs `HTMLCanvasElement.toDataURL`, `toBlob`, and
/// `transferControlToOffscreen`.
pub(crate) fn install_element_methods<'gc>(
    scope: &mut GcScope<'gc>,
    proto: Gc<'gc, JsCell>,
    object_proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
) -> Result<(), GcError> {
    install_enumerable(
        scope,
        proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "toDataURL",
                id: N_CANVAS_TO_DATA_URL,
                length: 0,
            },
            Method {
                name: "toBlob",
                id: N_CANVAS_TO_BLOB,
                length: 1,
            },
            Method {
                name: "transferControlToOffscreen",
                id: N_CANVAS_TRANSFER_CONTROL,
                length: 0,
            },
        ],
    )
}

fn install_illegal_interface<'gc>(
    scope: &mut GcScope<'gc>,
    global: Gc<'gc, JsCell>,
    cache: Gc<'gc, JsCell>,
    object_proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
    name: &str,
    cache_key: &str,
    install_members: impl FnOnce(&mut GcScope<'gc>, Gc<'gc, JsCell>) -> Result<(), GcError>,
) -> Result<Gc<'gc, JsCell>, GcError> {
    let proto = ordinary(scope)?;
    set_proto(scope, proto, object_proto)?;
    install_members(scope, proto)?;
    def_brand(scope, proto, string_proto, name)?;
    let ctor = def_interface(scope, name, proto, function_proto, None)?;
    def_gc(scope, cache, cache_key, proto, false, false, false)?;
    def_gc(scope, global, name, ctor, true, false, true)?;
    Ok(proto)
}

/// Installs the canvas-related interfaces that are not part of the HTML
/// element interface table: `TextMetrics`, `CanvasGradient`, `CanvasPattern`,
/// `ImageBitmap`, `ImageBitmapRenderingContext`, `OffscreenCanvas`, and
/// `OffscreenCanvasRenderingContext2D`, plus the `ImageData` accessors.
#[allow(clippy::too_many_arguments)]
pub(crate) fn install_extra<'gc>(
    scope: &mut GcScope<'gc>,
    global: Gc<'gc, JsCell>,
    cache: Gc<'gc, JsCell>,
    object_proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
    event_target_proto: Gc<'gc, JsCell>,
    event_target_ctor: Gc<'gc, JsCell>,
    image_data_proto: Gc<'gc, JsCell>,
    canvas_element_proto: Gc<'gc, JsCell>,
) -> Result<(), GcError> {
    install_element_methods(
        scope,
        canvas_element_proto,
        object_proto,
        string_proto,
        function_proto,
    )?;
    for (key, id) in [
        ("width", N_IMAGE_DATA_WIDTH),
        ("height", N_IMAGE_DATA_HEIGHT),
        ("data", N_IMAGE_DATA_DATA),
        ("pixelFormat", N_IMAGE_DATA_PIXEL_FORMAT),
        ("colorSpace", N_IMAGE_DATA_COLOR_SPACE),
    ] {
        def_dom_attribute(scope, image_data_proto, key, id, function_proto)?;
    }

    install_illegal_interface(
        scope,
        global,
        cache,
        object_proto,
        string_proto,
        function_proto,
        "TextMetrics",
        TEXT_METRICS_PROTO_KEY,
        |scope, proto| {
            for (key, id) in [
                ("width", N_TEXT_METRICS_WIDTH),
                ("actualBoundingBoxLeft", N_TEXT_METRICS_ACTUAL_LEFT),
                ("actualBoundingBoxRight", N_TEXT_METRICS_ACTUAL_RIGHT),
                ("fontBoundingBoxAscent", N_TEXT_METRICS_FONT_ASCENT),
                ("fontBoundingBoxDescent", N_TEXT_METRICS_FONT_DESCENT),
                ("actualBoundingBoxAscent", N_TEXT_METRICS_ACTUAL_ASCENT),
                ("actualBoundingBoxDescent", N_TEXT_METRICS_ACTUAL_DESCENT),
                ("emHeightAscent", N_TEXT_METRICS_EM_ASCENT),
                ("emHeightDescent", N_TEXT_METRICS_EM_DESCENT),
                ("hangingBaseline", N_TEXT_METRICS_HANGING),
                ("alphabeticBaseline", N_TEXT_METRICS_ALPHABETIC),
                ("ideographicBaseline", N_TEXT_METRICS_IDEOGRAPHIC),
            ] {
                def_dom_attribute(scope, proto, key, id, function_proto)?;
            }
            Ok(())
        },
    )?;

    install_illegal_interface(
        scope,
        global,
        cache,
        object_proto,
        string_proto,
        function_proto,
        "CanvasGradient",
        GRADIENT_PROTO_KEY,
        |scope, proto| {
            install_enumerable(
                scope,
                proto,
                object_proto,
                string_proto,
                function_proto,
                &[Method {
                    name: "addColorStop",
                    id: N_CANVAS_GRADIENT_ADD_COLOR_STOP,
                    length: 2,
                }],
            )
        },
    )?;
    install_illegal_interface(
        scope,
        global,
        cache,
        object_proto,
        string_proto,
        function_proto,
        "CanvasPattern",
        PATTERN_PROTO_KEY,
        |scope, proto| {
            install_enumerable(
                scope,
                proto,
                object_proto,
                string_proto,
                function_proto,
                &[Method {
                    name: "setTransform",
                    id: N_CANVAS_PATTERN_SET_TRANSFORM,
                    length: 0,
                }],
            )
        },
    )?;
    install_illegal_interface(
        scope,
        global,
        cache,
        object_proto,
        string_proto,
        function_proto,
        "ImageBitmap",
        IMAGE_BITMAP_PROTO_KEY,
        |scope, proto| {
            for (key, id) in [
                ("width", N_IMAGE_BITMAP_WIDTH),
                ("height", N_IMAGE_BITMAP_HEIGHT),
            ] {
                def_dom_attribute(scope, proto, key, id, function_proto)?;
            }
            install_enumerable(
                scope,
                proto,
                object_proto,
                string_proto,
                function_proto,
                &[Method {
                    name: "close",
                    id: N_IMAGE_BITMAP_CLOSE,
                    length: 0,
                }],
            )
        },
    )?;
    install_illegal_interface(
        scope,
        global,
        cache,
        object_proto,
        string_proto,
        function_proto,
        "ImageBitmapRenderingContext",
        BITMAP_RENDERER_PROTO_KEY,
        |scope, proto| {
            def_dom_attribute(scope, proto, "canvas", N_IBR_CANVAS, function_proto)?;
            install_enumerable(
                scope,
                proto,
                object_proto,
                string_proto,
                function_proto,
                &[Method {
                    name: "transferFromImageBitmap",
                    id: N_IBR_TRANSFER_FROM_IMAGE_BITMAP,
                    length: 1,
                }],
            )
        },
    )?;
    install_illegal_interface(
        scope,
        global,
        cache,
        object_proto,
        string_proto,
        function_proto,
        "OffscreenCanvasRenderingContext2D",
        OFFSCREEN_CONTEXT_PROTO_KEY,
        |scope, proto| {
            install_context_members(
                scope,
                proto,
                "OffscreenCanvasRenderingContext2D",
                object_proto,
                string_proto,
                function_proto,
            )
        },
    )?;

    let offscreen_proto = ordinary(scope)?;
    set_proto(scope, offscreen_proto, event_target_proto)?;
    for (key, getter, setter) in [
        ("width", N_OFFSCREEN_WIDTH, N_OFFSCREEN_WIDTH_SET),
        ("height", N_OFFSCREEN_HEIGHT, N_OFFSCREEN_HEIGHT_SET),
        (
            "oncontextlost",
            N_OFFSCREEN_ON_CONTEXT_LOST,
            N_OFFSCREEN_ON_CONTEXT_LOST_SET,
        ),
        (
            "oncontextrestored",
            N_OFFSCREEN_ON_CONTEXT_RESTORED,
            N_OFFSCREEN_ON_CONTEXT_RESTORED_SET,
        ),
    ] {
        def_dom_accessor(
            scope,
            offscreen_proto,
            key,
            getter,
            Some(setter),
            function_proto,
        )?;
    }
    install_enumerable(
        scope,
        offscreen_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "getContext",
                id: N_OFFSCREEN_GET_CONTEXT,
                length: 1,
            },
            Method {
                name: "transferToImageBitmap",
                id: N_OFFSCREEN_TRANSFER_TO_BITMAP,
                length: 0,
            },
            Method {
                name: "convertToBlob",
                id: N_OFFSCREEN_CONVERT_TO_BLOB,
                length: 0,
            },
        ],
    )?;
    def_brand(scope, offscreen_proto, string_proto, "OffscreenCanvas")?;
    let offscreen_ctor = def_constructible_interface(
        scope,
        "OffscreenCanvas",
        2,
        N_OFFSCREEN_CANVAS_CTOR,
        offscreen_proto,
        function_proto,
        Some(event_target_ctor),
    )?;
    def_gc(
        scope,
        cache,
        OFFSCREEN_CANVAS_PROTO_KEY,
        offscreen_proto,
        false,
        false,
        false,
    )?;
    def_gc(
        scope,
        global,
        "OffscreenCanvas",
        offscreen_ctor,
        true,
        false,
        true,
    )?;
    Ok(())
}
