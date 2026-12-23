use super::*;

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
                cell.set_proto(token.field(proto));
                cell.set_primitive_id(BITMAP_RENDERER_FLAG);
                cell.set_text(element.to_string());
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
            cell.set_proto(token.field(proto));
            cell.set_primitive_id(space_id);
            cell.set_text(element.to_string());
            cell.assign_name(DEFAULT_FILL);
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
        let style = self.scope.get(cell).map_err(fail_gc)?.name().to_owned();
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
            .mutate_cell(cell, |cell, _| cell.set_name(style))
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
        let fallback_style = self.scope.get(cell).map_err(fail_gc)?.name().to_owned();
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
            && self.scope.get(first_cell).map_err(fail_gc)?.primitive_id() == EL_UINT8_CLAMPED
        {
            let sw = self.nonzero_image_edge(arg(args, 1))?;
            let data_len = usize::try_from(
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                {
                    self.scope.get(first_cell).map_err(fail_gc)?.length() as u64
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
                    .write_field(obj_cell, |c| c.proto(), Some(proto_cell))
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
    pub(super) fn parse_color_space_settings(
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

    pub(super) fn canvas_element(&mut self, this: Val<'gc>) -> Result<u64, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        let name = self.dom_host_call(|host| host.local_name(element))?;
        let namespace = self.dom_host_call(|host| host.namespace_uri(element))?;
        if name != "canvas" || namespace.as_deref() != Some(HTML_NAMESPACE) {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(element)
    }

    pub(super) fn context_cell(&mut self, this: Val<'gc>) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.kind(cell)? != KIND_CANVAS_CONTEXT {
            return Err(self.type_error("Illegal invocation"));
        }
        let primitive_id = self.scope.get(cell).map_err(fail_gc)?.primitive_id();
        if primitive_id & BITMAP_RENDERER_FLAG != 0 {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(cell)
    }

    pub(super) fn context_is_display_p3(&self, cell: Gc<'gc, JsCell>) -> Result<bool, Fail<'gc>> {
        Ok(self.scope.get(cell).map_err(fail_gc)?.primitive_id() & 1 == SPACE_DISPLAY_P3)
    }

    pub(super) fn context_is_offscreen(&self, cell: Gc<'gc, JsCell>) -> Result<bool, Fail<'gc>> {
        Ok(self.scope.get(cell).map_err(fail_gc)?.primitive_id() & OFFSCREEN_CONTEXT_FLAG != 0)
    }

    pub(super) fn context_element(&mut self, cell: Gc<'gc, JsCell>) -> Result<u64, Fail<'gc>> {
        let text = self.scope.get(cell).map_err(fail_gc)?.text().to_owned();
        text.parse::<u64>()
            .map_err(|_| host("canvas context holds a corrupt element handle"))
    }

    pub(super) fn bitmap_axis(
        &mut self,
        element: u64,
        name: &str,
        default: u32,
    ) -> Result<u32, Fail<'gc>> {
        let raw = self.dom_host_call(|host| host.get_attribute(element, name))?;
        Ok(reflected_unsigned(raw.as_deref(), default))
    }

    pub(super) fn reset_fill_style(&mut self, element: u64) -> Result<(), Fail<'gc>> {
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
            .mutate_cell(cell, |cell, _| cell.assign_name(DEFAULT_FILL))
            .map_err(fail_gc)?;
        Ok(())
    }

    pub(super) fn ctx_element_checked(&mut self, this: Val<'gc>) -> Result<u64, Fail<'gc>> {
        let cell = self.context_cell(this)?;
        self.context_element(cell)
    }

    pub(super) fn path2d_key(&self, value: Val<'gc>) -> Result<Option<u64>, Fail<'gc>> {
        let Some(cell) = value.cell else {
            return Ok(None);
        };
        let obj = self.scope.get(cell).map_err(fail_gc)?;
        let Some(prop) = obj.props().iter().find(|p| {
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
                        .write_field(cell, |c| c.proto(), Some(proto_cell))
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

    pub(super) fn c2d_state(&mut self, element: u64) -> &mut Canvas2dState {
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
        let fill_cell_name = self.scope.get(cell).map_err(fail_gc)?.name().to_owned();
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
                .mutate_cell(cell, |c, _| c.set_name(fill))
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
        let fallback = self.scope.get(cell).map_err(fail_gc)?.name().to_owned();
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
}
