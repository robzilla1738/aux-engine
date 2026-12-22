use super::*;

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
