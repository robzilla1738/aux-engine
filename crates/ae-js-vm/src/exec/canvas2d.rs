//! `HTMLCanvasElement` and `CanvasRenderingContext2D` for a solid fill.
//!
//! Spec: WHATWG HTML, the `canvas` element. `getContext("2d")` returns one
//! branded context object per canvas; any other type returns `null`. `width`
//! and `height` reflect the content attributes and default to 300 and 150.
//! `fillStyle` stores a CSS color string parsed by `ae-css`. `fillRect` writes
//! the resolved sRGB bytes into the host bitmap. Text, paths, `drawImage`, and
//! animation frames are not implemented.

use ae_css::{Rgba, parse_color};
use ae_gc::Gc;

use super::exec_run::fail_gc;
use super::{Fail, Interp, PKey, Val, host};
use crate::CanvasFill;
use crate::cell::{JsCell, KIND_CANVAS_CONTEXT};
use crate::native::{
    DOM_CACHE_ROOT, N_CANVAS_FILL_RECT, N_CANVAS_FILL_STYLE, N_CANVAS_FILL_STYLE_SET,
    N_CANVAS_GET_CONTEXT, N_CANVAS_HEIGHT, N_CANVAS_HEIGHT_SET, N_CANVAS_WIDTH, N_CANVAS_WIDTH_SET,
};
use crate::value;

/// Cache key of `CanvasRenderingContext2D.prototype` on the DOM handle cache.
pub(crate) const CONTEXT_PROTO_KEY: &str = "canvas.2d.proto";

/// HTML namespace URI. Same string as [`super::dom::HTML_NAMESPACE_URI`].
const HTML_NAMESPACE: &str = "http://www.w3.org/1999/xhtml";

/// Default canvas bitmap width. WHATWG HTML, the `canvas` element.
const DEFAULT_WIDTH: u32 = 300;
/// Default canvas bitmap height. WHATWG HTML, the `canvas` element.
const DEFAULT_HEIGHT: u32 = 150;

/// Initial `fillStyle`. The canvas spec's default is opaque black.
const DEFAULT_FILL: &str = "#000000";

/// Whether `id` is a canvas native.
pub(crate) fn owns(id: u32) -> bool {
    (N_CANVAS_GET_CONTEXT..=N_CANVAS_FILL_RECT).contains(&id)
}

/// Dispatches canvas natives.
pub(crate) fn call<'gc>(
    vm: &mut Interp<'gc>,
    id: u32,
    this: Val<'gc>,
    args: &[Val<'gc>],
) -> Result<Val<'gc>, Fail<'gc>> {
    let arg = |index: usize| args.get(index).copied().unwrap_or_else(Val::undef);
    match id {
        N_CANVAS_GET_CONTEXT => vm.canvas_get_context(this, arg(0), args.len()),
        N_CANVAS_WIDTH => vm.canvas_dimension(this, "width", DEFAULT_WIDTH),
        N_CANVAS_WIDTH_SET => vm.canvas_set_dimension(this, "width", arg(0)),
        N_CANVAS_HEIGHT => vm.canvas_dimension(this, "height", DEFAULT_HEIGHT),
        N_CANVAS_HEIGHT_SET => vm.canvas_set_dimension(this, "height", arg(0)),
        N_CANVAS_FILL_STYLE => vm.canvas_fill_style(this),
        N_CANVAS_FILL_STYLE_SET => vm.canvas_set_fill_style(this, arg(0)),
        N_CANVAS_FILL_RECT => vm.canvas_fill_rect(this, args),
        _ => Err(host(format!("unknown canvas native {id}"))),
    }
}

impl<'gc> Interp<'gc> {
    fn canvas_get_context(
        &mut self,
        this: Val<'gc>,
        type_arg: Val<'gc>,
        argc: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if argc == 0 {
            return Err(self.type_error("getContext requires a context type"));
        }
        let element = self.canvas_element(this)?;
        let context_type = self.to_string(type_arg)?;
        // Only `"2d"` is supported. An unsupported id, including `"webgl"`,
        // returns null and does not stick a context mode.
        if context_type != "2d" {
            return Ok(Val::null());
        }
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
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_CANVAS_CONTEXT);
            cell.proto = token.field(proto_cell);
            cell.text = element.to_string();
            DEFAULT_FILL.clone_into(&mut cell.name);
            cell
        })?;
        let value = Val::from_cell(cell);
        self.def_val(cache, &PKey::Str(key), value, true, false, true)?;
        Ok(value)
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
        let style = self.to_string(value)?;
        // An unparsable color leaves the previous style in place.
        if parse_color(&style).is_err() {
            return Ok(Val::undef());
        }
        self.scope
            .mutate_cell(cell, |cell, _| cell.name = style)
            .map_err(fail_gc)?;
        Ok(Val::undef())
    }

    fn canvas_fill_rect(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if args.len() < 4 {
            return Err(self.type_error("fillRect requires 4 arguments"));
        }
        let cell = self.context_cell(this)?;
        let x = self.to_number(arg(args, 0))?;
        let y = self.to_number(arg(args, 1))?;
        let w = self.to_number(arg(args, 2))?;
        let h = self.to_number(arg(args, 3))?;
        if ![x, y, w, h].iter().all(|value| value.is_finite()) {
            return Ok(Val::undef());
        }
        let style = self.scope.get(cell).map_err(fail_gc)?.name.clone();
        let element = self.context_element(cell)?;
        let bitmap_width = self.bitmap_axis(element, "width", DEFAULT_WIDTH)?;
        let bitmap_height = self.bitmap_axis(element, "height", DEFAULT_HEIGHT)?;
        let color = resolve_fill(&style);
        self.dom_host_call(|host| {
            host.canvas_fill_rect(
                element,
                CanvasFill {
                    bitmap_width,
                    bitmap_height,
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

/// Resolves a stored CSS color to straight sRGB bytes.
///
/// `currentcolor` uses opaque black, which is the canvas default color. A
/// string the setter already accepted still resolves; a failure falls back to
/// black rather than inventing a channel.
fn resolve_fill(style: &str) -> [u8; 4] {
    parse_color(style).map_or([0, 0, 0, 255], |color| {
        color.resolve(Rgba::BLACK, false).to_u8_rgba()
    })
}

/// HTML reflection of an unsigned long with `default` when the attribute is
/// missing, not a non-negative integer, or above `2^31 - 1`.
///
/// Spec: WHATWG HTML, rules for parsing non-negative integers, and reflecting
/// content attributes in IDL attributes (unsigned long).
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
