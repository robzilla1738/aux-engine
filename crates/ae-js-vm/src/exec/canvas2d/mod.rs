//! `HTMLCanvasElement`, `CanvasRenderingContext2D`, and `ImageData`.
//!
//! Spec: WHATWG HTML, the `canvas` element and `2d` context (`srgb` and
//! `display-p3` backing stores), plus W3C CSS Color Level 4 §13.2 perceptual
//! Oklch gamut mapping for out-of-gamut CSS colors painted into 8-bit buffers.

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
use ae_css::color::{PredefinedColorSpace, convert_pixel_color_space};
use ae_css::{Rgba, parse_color};
use ae_gc::{Gc, GcError, GcScope};

mod draw;
mod extra;
mod install;

pub(crate) use self::draw::*;
use self::extra::*;
pub(crate) use self::install::*;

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

// --- Canvas 2D completion, TextMetrics, gradients, patterns, ImageData ---

type CanvasStringField = for<'a> fn(&'a CanvasSaved) -> &'a str;

type CanvasStringSet = for<'a> fn(&'a mut CanvasSaved, &'a str);
