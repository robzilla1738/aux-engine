//! `HTMLCanvasElement`, `CanvasRenderingContext2D`, and `ImageData`.
//!
//! Spec: WHATWG HTML, the `canvas` element and `2d` context (`srgb` and
//! `display-p3` backing stores), plus W3C CSS Color Level 4 §13.2 perceptual
//! Oklch gamut mapping for out-of-gamut CSS colors painted into 8-bit buffers.

use ae_css::color::{PredefinedColorSpace, convert_pixel_color_space};
use ae_css::{Rgba, parse_color};
use ae_gc::Gc;

use super::exec_run::fail_gc;
use super::{Fail, Interp, PKey, Val, host};
use crate::buffer::EL_UINT8_CLAMPED;
use crate::cell::{JsCell, KIND_CANVAS_CONTEXT, KIND_TYPED_ARRAY};
use crate::native::{
    DOM_CACHE_ROOT, N_CANVAS_CLEAR_RECT, N_CANVAS_CREATE_IMAGE_DATA, N_CANVAS_FILL_RECT,
    N_CANVAS_FILL_STYLE, N_CANVAS_FILL_STYLE_SET, N_CANVAS_GET_CONTEXT,
    N_CANVAS_GET_CONTEXT_ATTRIBUTES, N_CANVAS_GET_IMAGE_DATA, N_CANVAS_HEIGHT, N_CANVAS_HEIGHT_SET,
    N_CANVAS_PUT_IMAGE_DATA, N_CANVAS_WIDTH, N_CANVAS_WIDTH_SET, N_IMAGE_DATA_CTOR,
    apply_new_target,
};
use crate::{CanvasFill, CanvasPut, value};

/// Cache key of `CanvasRenderingContext2D.prototype` on the DOM handle cache.
pub(crate) const CONTEXT_PROTO_KEY: &str = "canvas.2d.proto";
/// Cache key of `ImageData.prototype` on the DOM handle cache.
pub(crate) const IMAGE_DATA_PROTO_KEY: &str = "canvas.imagedata.proto";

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

/// Largest bitmap edge this host will allocate.
const MAX_IMAGE_DATA_EDGE: u64 = 4096;
/// Largest `ImageData` allocation in bytes.
const MAX_IMAGE_DATA_BYTES: u64 = 16 * 1024 * 1024;

/// Whether `id` is a canvas or `ImageData` native.
pub(crate) fn owns(id: u32) -> bool {
    (N_CANVAS_GET_CONTEXT..=N_IMAGE_DATA_CTOR).contains(&id)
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
        // Only `"2d"` is supported. An unsupported id, including `"webgl"`,
        // returns null and does not stick a context mode.
        if context_type != "2d" {
            return Ok(Val::null());
        }
        let requested_p3 = self.parse_color_space_settings(args.get(1).copied(), false)?;
        let cache = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_CACHE_ROOT)
            .map_err(fail_gc)?;
        let key = format!("c2d{element}");
        let cached = self.get_str(Val::from_cell(cache), &key)?;
        if !self.is_undefined(cached) {
            return Ok(cached);
        }
        let proto = self.get_str(Val::from_cell(cache), CONTEXT_PROTO_KEY)?;
        let Some(proto_cell) = proto.cell else {
            return Err(host("CanvasRenderingContext2D prototype is not installed"));
        };
        let space_id = if requested_p3 {
            SPACE_DISPLAY_P3
        } else {
            SPACE_SRGB
        };
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_CANVAS_CONTEXT);
            cell.proto = token.field(proto_cell);
            cell.primitive_id = space_id;
            cell.text = element.to_string();
            DEFAULT_FILL.clone_into(&mut cell.name);
            cell
        })?;
        let value = Val::from_cell(cell);
        self.def_val(cache, &PKey::Str(key), value, true, false, true)?;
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
            &PKey::Str("alpha".to_owned()),
            Val::bool(true),
            true,
            true,
            true,
        )?;
        self.def_val(
            attrs_cell,
            &PKey::Str("colorSpace".to_owned()),
            space_val,
            true,
            true,
            true,
        )?;
        self.def_val(
            attrs_cell,
            &PKey::Str("desynchronized".to_owned()),
            Val::bool(false),
            true,
            true,
            true,
        )?;
        self.def_val(
            attrs_cell,
            &PKey::Str("willReadFrequently".to_owned()),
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
            return Ok(Val::undef());
        }
        let style = self.to_string(value)?;
        // WHATWG HTML Canvas 2D: an unparsable CSS color string leaves the
        // previous fillStyle unchanged.
        if parse_color(&style).is_err() {
            return Ok(Val::undef());
        }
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
        let style = self.scope.get(cell).map_err(fail_gc)?.name.clone();
        let element = self.context_element(cell)?;
        let bitmap_width = self.bitmap_axis(element, "width", DEFAULT_WIDTH)?;
        let bitmap_height = self.bitmap_axis(element, "height", DEFAULT_HEIGHT)?;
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
        let buffer = self.alloc_buffer(len, None, Some(rgba))?;
        #[allow(clippy::cast_precision_loss)]
        let data = self.make_typed(EL_UINT8_CLAMPED, buffer, 0, len as f64, Val::undef())?;
        self.wrap_existing_image_data(width, height, display_p3, data, new_target)
    }

    fn wrap_existing_image_data(
        &mut self,
        width: u32,
        height: u32,
        display_p3: bool,
        data: Val<'gc>,
        new_target: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cache = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_CACHE_ROOT)
            .map_err(fail_gc)?;
        let proto = self.get_str(Val::from_cell(cache), IMAGE_DATA_PROTO_KEY)?;
        let obj = self.new_object()?;
        if let (Some(obj_cell), Some(proto_cell)) = (obj.cell, proto.cell) {
            self.scope
                .write_field(obj_cell, |c| &c.proto, Some(proto_cell))
                .map_err(fail_gc)?;
            let cs = self.new_string(color_space_str(display_p3))?;
            self.def_val(
                obj_cell,
                &PKey::Str("data".to_owned()),
                data,
                false,
                true,
                false,
            )?;
            self.def_val(
                obj_cell,
                &PKey::Str("width".to_owned()),
                Val::number(f64::from(width)),
                false,
                true,
                true,
            )?;
            self.def_val(
                obj_cell,
                &PKey::Str("height".to_owned()),
                Val::number(f64::from(height)),
                false,
                true,
                true,
            )?;
            self.def_val(
                obj_cell,
                &PKey::Str("colorSpace".to_owned()),
                cs,
                false,
                true,
                true,
            )?;
        }
        apply_new_target(self, obj, new_target)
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
        Ok(cell)
    }

    fn context_is_display_p3(&self, cell: Gc<'gc, JsCell>) -> Result<bool, Fail<'gc>> {
        Ok(self.scope.get(cell).map_err(fail_gc)?.primitive_id == SPACE_DISPLAY_P3)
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
