//! CSSOM View hit testing, client rectangles and HTML element offsets.
//!
//! Spec: CSSOM View §§5–7. The VM checks the receiver and builds the
//! `DOMRect`-like object. The host owns the fragment tree. A host with no
//! layout reports no hit and an empty rect.

use super::{Fail, Interp, PKey, Val, fail_gc, host};
use crate::ClientRect;
use crate::cell::{JsCell, KIND_DOM_RECT_LIST};
use crate::native::{
    DOM_RECT_LIST_PROTO_ROOT, N_DOM_CLIENT_HEIGHT, N_DOM_CLIENT_LEFT, N_DOM_CLIENT_TOP,
    N_DOM_CLIENT_WIDTH, N_DOM_ELEMENT_FROM_POINT, N_DOM_ELEMENT_SCROLL, N_DOM_ELEMENT_SCROLL_BY,
    N_DOM_ELEMENT_SCROLL_INTO_VIEW, N_DOM_ELEMENTS_FROM_POINT, N_DOM_GET_BOUNDING_CLIENT_RECT,
    N_DOM_GET_CLIENT_RECTS, N_DOM_OFFSET_HEIGHT, N_DOM_OFFSET_LEFT, N_DOM_OFFSET_PARENT,
    N_DOM_OFFSET_TOP, N_DOM_OFFSET_WIDTH, N_DOM_RECT_LIST_ITEM, N_DOM_RECT_LIST_LENGTH,
    N_DOM_SCROLL_HEIGHT, N_DOM_SCROLL_LEFT, N_DOM_SCROLL_LEFT_SET, N_DOM_SCROLL_TOP,
    N_DOM_SCROLL_TOP_SET, N_DOM_SCROLL_WIDTH, N_WINDOW_INNER_HEIGHT, N_WINDOW_INNER_WIDTH,
    N_WINDOW_SCROLL, N_WINDOW_SCROLL_BY, N_WINDOW_SCROLL_X, N_WINDOW_SCROLL_Y,
};

/// Whether `id` is a hit-testing native.
pub(crate) fn owns(id: u32) -> bool {
    matches!(
        id,
        N_DOM_ELEMENT_FROM_POINT..=N_WINDOW_INNER_HEIGHT
            | N_DOM_CLIENT_TOP..=N_DOM_SCROLL_LEFT_SET
            | N_WINDOW_SCROLL_X..=N_WINDOW_SCROLL_BY
            | N_DOM_ELEMENT_SCROLL..=N_DOM_ELEMENT_SCROLL_INTO_VIEW
    )
}

/// Dispatches the hit-testing natives.
pub(crate) fn call<'gc>(
    vm: &mut Interp<'gc>,
    id: u32,
    this: Val<'gc>,
    args: &[Val<'gc>],
) -> Result<Val<'gc>, Fail<'gc>> {
    let arg = |index: usize| args.get(index).copied().unwrap_or_else(Val::undef);
    match id {
        N_DOM_ELEMENT_FROM_POINT => vm.element_from_point(this, arg(0), arg(1)),
        N_DOM_ELEMENTS_FROM_POINT => vm.elements_from_point(this, arg(0), arg(1)),
        N_WINDOW_INNER_WIDTH => vm.window_viewport_dimension(true),
        N_WINDOW_INNER_HEIGHT => vm.window_viewport_dimension(false),
        N_WINDOW_SCROLL_X => vm.window_scroll_get(true),
        N_WINDOW_SCROLL_Y => vm.window_scroll_get(false),
        N_WINDOW_SCROLL => vm.window_scroll_apply(args, false),
        N_WINDOW_SCROLL_BY => vm.window_scroll_apply(args, true),
        N_DOM_GET_BOUNDING_CLIENT_RECT => vm.bounding_client_rect(this),
        N_DOM_GET_CLIENT_RECTS => vm.client_rect_list(this),
        N_DOM_RECT_LIST_LENGTH => vm.rect_list_length(this).map(Val::number),
        N_DOM_RECT_LIST_ITEM => vm.rect_list_item(this, args.first().copied()),
        N_DOM_OFFSET_PARENT..=N_DOM_OFFSET_HEIGHT => vm.html_offset_member(this, id),
        N_DOM_CLIENT_TOP..=N_DOM_SCROLL_HEIGHT => vm.element_client_scroll_member(this, id),
        N_DOM_SCROLL_TOP_SET => vm.element_scroll_offset_set(this, arg(0), true),
        N_DOM_SCROLL_LEFT_SET => vm.element_scroll_offset_set(this, arg(0), false),
        N_DOM_ELEMENT_SCROLL => vm.element_scroll_apply(this, args, false),
        N_DOM_ELEMENT_SCROLL_BY => vm.element_scroll_apply(this, args, true),
        N_DOM_ELEMENT_SCROLL_INTO_VIEW => vm.element_scroll_into_view(this),
        _ => Err(host("unknown hit-test native")),
    }
}

impl<'gc> Interp<'gc> {
    /// CSSOM View §7. Round only after subtracting the padding edge.
    fn html_offset_member(&mut self, this: Val<'gc>, id: u32) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        let offsets = self.dom_host_call(|host| host.element_offsets(element))?;
        let value = match id {
            N_DOM_OFFSET_PARENT => {
                return offsets
                    .parent
                    .map_or(Ok(Val::null()), |parent| self.dom_wrap(parent));
            }
            N_DOM_OFFSET_LEFT => offsets.rect.x,
            N_DOM_OFFSET_TOP => offsets.rect.y,
            N_DOM_OFFSET_WIDTH => offsets.rect.width,
            N_DOM_OFFSET_HEIGHT => offsets.rect.height,
            _ => return Err(host("unknown HTML offset member")),
        };
        Ok(Val::number(value.round() + 0.0))
    }

    /// CSSOM View §7 (`clientTop`, `clientLeft`, `clientWidth`, `clientHeight`,
    /// `scrollTop`, `scrollLeft`, `scrollWidth`, `scrollHeight`).
    fn element_client_scroll_member(
        &mut self,
        this: Val<'gc>,
        id: u32,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        let metrics = self.dom_host_call(|host| host.layout_box_metrics(element))?;
        if matches!(id, N_DOM_SCROLL_TOP | N_DOM_SCROLL_LEFT) {
            if !metrics.has_box || metrics.is_inline {
                return Ok(Val::number(0.0));
            }
            let key = if id == N_DOM_SCROLL_TOP {
                "\0scrollTop"
            } else {
                "\0scrollLeft"
            };
            let stored = self.get_str(this, key)?;
            let raw = if self.is_undefined(stored) {
                0.0
            } else {
                self.to_number(stored)?
            };
            let max_scroll = if id == N_DOM_SCROLL_TOP {
                let ch = (metrics.border_box.height - metrics.border_top - metrics.border_bottom)
                    .max(0.0);
                (metrics.scroll_height - ch).max(0.0)
            } else {
                let cw = (metrics.border_box.width - metrics.border_left - metrics.border_right)
                    .max(0.0);
                (metrics.scroll_width - cw).max(0.0)
            };
            return Ok(Val::number(raw.clamp(0.0, max_scroll) + 0.0));
        }
        if !metrics.has_box {
            return Ok(Val::number(0.0));
        }
        if metrics.is_root_element {
            let (vw, vh) = self.dom_host_call(|host| {
                let size = host.viewport_size();
                Ok::<(f64, f64), crate::DomHostError>(size)
            })?;
            let value = match id {
                N_DOM_CLIENT_TOP | N_DOM_CLIENT_LEFT => 0.0,
                N_DOM_CLIENT_WIDTH => vw,
                N_DOM_CLIENT_HEIGHT => vh,
                N_DOM_SCROLL_WIDTH => vw.max(metrics.scroll_width),
                N_DOM_SCROLL_HEIGHT => vh.max(metrics.scroll_height),
                _ => 0.0,
            };
            return Ok(Val::number(value.round() + 0.0));
        }
        if metrics.is_inline {
            return Ok(Val::number(0.0));
        }
        let pad_w =
            (metrics.border_box.width - metrics.border_left - metrics.border_right).max(0.0);
        let pad_h =
            (metrics.border_box.height - metrics.border_top - metrics.border_bottom).max(0.0);
        let value = match id {
            N_DOM_CLIENT_TOP => metrics.border_top,
            N_DOM_CLIENT_LEFT => metrics.border_left,
            N_DOM_CLIENT_WIDTH => pad_w,
            N_DOM_CLIENT_HEIGHT => pad_h,
            N_DOM_SCROLL_WIDTH => metrics.scroll_width.max(pad_w),
            N_DOM_SCROLL_HEIGHT => metrics.scroll_height.max(pad_h),
            _ => 0.0,
        };
        Ok(Val::number(value.round() + 0.0))
    }

    fn element_scroll_offset_set(
        &mut self,
        this: Val<'gc>,
        val: Val<'gc>,
        is_top: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        let n = self.to_number(val)?;
        if !n.is_finite() {
            return Ok(Val::undef());
        }
        let metrics = self.dom_host_call(|host| host.layout_box_metrics(element))?;
        if !metrics.has_box
            || metrics.is_inline
            || (!metrics.clips_overflow && !metrics.is_root_element)
        {
            return Ok(Val::undef());
        }
        let max_scroll = if is_top {
            let ch =
                (metrics.border_box.height - metrics.border_top - metrics.border_bottom).max(0.0);
            (metrics.scroll_height - ch).max(0.0)
        } else {
            let cw =
                (metrics.border_box.width - metrics.border_left - metrics.border_right).max(0.0);
            (metrics.scroll_width - cw).max(0.0)
        };
        let clamped = n.clamp(0.0, max_scroll) + 0.0;
        let (key, other_key) = if is_top {
            ("\0scrollTop", "\0scrollLeft")
        } else {
            ("\0scrollLeft", "\0scrollTop")
        };
        let other_stored = self.get_str(this, other_key)?;
        let other = if self.is_undefined(other_stored) {
            0.0
        } else {
            self.to_number(other_stored)?.max(0.0)
        };
        if let Some(cell) = this.cell {
            self.def_val(
                cell,
                &PKey::Str(key.into()),
                Val::number(clamped),
                true,
                false,
                true,
            )?;
        }
        let (next_x, next_y) = if is_top {
            (other, clamped)
        } else {
            (clamped, other)
        };
        self.dom_host_call(|host| host.set_element_scroll_offset(element, next_x, next_y))?;
        Ok(Val::undef())
    }

    /// `Element.prototype.scroll` / `scrollTo` / `scrollBy` (CSSOM View §6.5).
    fn element_scroll_apply(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
        relative: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let _ = self.dom_element_handle(this)?;
        self.with_native_roots(|vm| {
            let this_root = vm.root_native(this);
            let first = args.first().copied().unwrap_or_else(Val::undef);
            let second = args.get(1).copied().unwrap_or_else(Val::undef);
            let first_root = vm.root_native(first);
            let second_root = vm.root_native(second);
            let mut set_x = None;
            let mut set_y = None;
            if args.len() == 1 && vm.is_object(first_root.get(vm))? {
                let left = vm.get_str(first_root.get(vm), "left")?;
                if !vm.is_undefined(left) {
                    let v = vm.to_number(left)?;
                    if v.is_finite() {
                        set_x = Some(v);
                    }
                }
                let top = vm.get_str(first_root.get(vm), "top")?;
                if !vm.is_undefined(top) {
                    let v = vm.to_number(top)?;
                    if v.is_finite() {
                        set_y = Some(v);
                    }
                }
            } else if args.len() >= 2 {
                let x = vm.to_number(first_root.get(vm))?;
                let y = vm.to_number(second_root.get(vm))?;
                if x.is_finite() {
                    set_x = Some(x);
                }
                if y.is_finite() {
                    set_y = Some(y);
                }
            } else if !vm.is_undefined(first_root.get(vm)) && !vm.is_null(first_root.get(vm)) {
                return Err(vm.type_error("Invalid scroll options"));
            }
            if let Some(dx) = set_x {
                let target_x = if relative {
                    let cur =
                        vm.element_client_scroll_member(this_root.get(vm), N_DOM_SCROLL_LEFT)?;
                    vm.to_number(cur)? + dx
                } else {
                    dx
                };
                let _ =
                    vm.element_scroll_offset_set(this_root.get(vm), Val::number(target_x), false)?;
            }
            if let Some(dy) = set_y {
                let target_y = if relative {
                    let cur =
                        vm.element_client_scroll_member(this_root.get(vm), N_DOM_SCROLL_TOP)?;
                    vm.to_number(cur)? + dy
                } else {
                    dy
                };
                let _ =
                    vm.element_scroll_offset_set(this_root.get(vm), Val::number(target_y), true)?;
            }
            Ok(Val::undef())
        })
    }

    /// `Element.prototype.scrollIntoView(arg)` (CSSOM View §6.5).
    fn element_scroll_into_view(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        let rect = self.dom_host_call(|host| host.bounding_client_rect(element))?;
        let cur_y = self.window_scroll_get(false)?;
        let cur_y = self.to_number(cur_y)?;
        let next_y = (cur_y + rect.y).max(0.0);
        if next_y.is_finite() {
            let cur_x = self.window_scroll_get(true)?;
            let cur_x = self.to_number(cur_x)?;
            self.store_window_scroll(cur_x, next_y)?;
        }
        Ok(Val::undef())
    }

    /// `Document.elementFromPoint(x, y)`, CSSOM View §5.
    fn element_from_point(
        &mut self,
        this: Val<'gc>,
        x: Val<'gc>,
        y: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let document = self.dom_document_handle(this)?;
        let x = self.to_number(x)?;
        let y = self.to_number(y)?;
        match self.dom_host_call(|host| host.element_from_point(document, x, y))? {
            Some(handle) => self.dom_wrap(handle),
            None => Ok(Val::null()),
        }
    }

    /// `Document.elementsFromPoint(x, y)`, CSSOM View §5.
    fn elements_from_point(
        &mut self,
        this: Val<'gc>,
        x: Val<'gc>,
        y: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let document = self.dom_document_handle(this)?;
        let x = self.to_number(x)?;
        let y = self.to_number(y)?;
        let handles = self.dom_host_call(|host| host.elements_from_point(document, x, y))?;
        let array = self.new_array()?;
        self.with_native_roots(|vm| {
            let array = vm.root_native(array);
            for (index, handle) in handles.into_iter().enumerate() {
                vm.safepoint_poll()?;
                let index =
                    u32::try_from(index).map_err(|_| host("elementsFromPoint list too long"))?;
                let element = vm.dom_wrap(handle)?;
                vm.create_data_index(array.get(vm), index, element)?;
            }
            Ok(array.get(vm))
        })
    }

    /// `Window.innerWidth` / `Window.innerHeight`, CSSOM View §4.
    pub(crate) fn window_viewport_dimension(&mut self, width: bool) -> Result<Val<'gc>, Fail<'gc>> {
        let (viewport_width, viewport_height) = self.dom_host_call(|host| {
            let size = host.viewport_size();
            Ok::<(f64, f64), crate::DomHostError>(size)
        })?;
        Ok(Val::number(if width {
            viewport_width
        } else {
            viewport_height
        }))
    }

    fn window_scroll_get(&mut self, horizontal: bool) -> Result<Val<'gc>, Fail<'gc>> {
        if self.dom_host.is_some()
            && let Some((x, y)) = self.dom_host_call_raw(|host| host.window_scroll_offset())?
        {
            return Ok(Val::number(if horizontal { x } else { y }));
        }
        let cache = self.dom_cache_value()?;
        let key = if horizontal {
            "\0winScrollX"
        } else {
            "\0winScrollY"
        };
        let raw = self.get_str(cache, key)?;
        let value = if self.is_undefined(raw) {
            0.0
        } else {
            self.to_number(raw)?
        };
        Ok(Val::number(value))
    }

    /// `Window.scroll` / `scrollTo` / `scrollBy` (CSSOM View §4.4).
    fn window_scroll_apply(
        &mut self,
        args: &[Val<'gc>],
        relative: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let (mut next_x, mut next_y) = if relative {
            let cur_x = self.window_scroll_get(true)?;
            let cur_y = self.window_scroll_get(false)?;
            (self.to_number(cur_x)?, self.to_number(cur_y)?)
        } else {
            (0.0, 0.0)
        };
        let first = args.first().copied().unwrap_or_else(Val::undef);
        if args.len() == 1 && self.is_object(first)? {
            let left = self.get_str(first, "left")?;
            let top = self.get_str(first, "top")?;
            if !self.is_undefined(left) {
                let v = self.to_number(left)?;
                if v.is_finite() {
                    next_x = if relative { next_x + v } else { v };
                }
            }
            if !self.is_undefined(top) {
                let v = self.to_number(top)?;
                if v.is_finite() {
                    next_y = if relative { next_y + v } else { v };
                }
            }
        } else if args.len() >= 2 {
            let x = self.to_number(first)?;
            let y = self.to_number(args[1])?;
            if x.is_finite() {
                next_x = if relative { next_x + x } else { x };
            }
            if y.is_finite() {
                next_y = if relative { next_y + y } else { y };
            }
        } else if !self.is_undefined(first) && !self.is_null(first) {
            return Err(self.type_error("Invalid scroll options"));
        }
        self.store_window_scroll(next_x.max(0.0), next_y.max(0.0))?;
        Ok(Val::undef())
    }

    /// Keeps the viewport's offset where paint reads it, or in the realm when
    /// no host paints.
    fn store_window_scroll(&mut self, x: f64, y: f64) -> Result<(), Fail<'gc>> {
        if self.dom_host.is_some()
            && self.dom_host_call(|host| host.set_window_scroll_offset(x, y))?
        {
            return Ok(());
        }
        let cache = self.dom_cache_value()?;
        self.set_str(cache, "\0winScrollX", Val::number(x), true)?;
        self.set_str(cache, "\0winScrollY", Val::number(y), true)?;
        Ok(())
    }

    /// `Element.getBoundingClientRect()`, CSSOM View §6.
    fn bounding_client_rect(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        let rect = self.dom_host_call(|host| host.bounding_client_rect(element))?;
        self.client_rect(rect)
    }

    /// Spec: CSSOM View §6, Element.getClientRects(). Snapshot each
    /// fragment in content order, including zero-sized boxes.
    fn client_rect_list(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let element = self.dom_element_handle(this)?;
        let rects = self.dom_host_call(|host| host.client_rects(element))?;
        let length = u32::try_from(rects.len()).map_err(|_| host("DOMRectList too long"))?;
        let proto = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_RECT_LIST_PROTO_ROOT)
            .map_err(fail_gc)?;
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_DOM_RECT_LIST);
            cell.set_proto(token.field(proto));
            cell.set_length(f64::from(length));
            cell
        })?;
        self.with_native_roots(|vm| {
            let list = vm.root_native(Val::from_cell(cell));
            for (index, rect) in (0..length).zip(rects) {
                vm.safepoint_poll()?;
                let value = vm.client_rect(rect)?;
                let cell = list
                    .get(vm)
                    .cell
                    .ok_or_else(|| host("missing DOMRectList"))?;
                vm.def_val(cell, &PKey::Index(index), value, false, true, true)?;
            }
            Ok(list.get(vm))
        })
    }

    /// Spec: Geometry Interfaces §4, DOMRectList.length.
    fn rect_list_length(&mut self, this: Val<'gc>) -> Result<f64, Fail<'gc>> {
        if let Some(cell) = this.cell {
            let list = self.scope.get(cell).map_err(fail_gc)?;
            if list.kind() == KIND_DOM_RECT_LIST {
                return Ok(list.length());
            }
        }
        Err(self.type_error("Expected a DOMRectList"))
    }

    /// Spec: Geometry Interfaces §4, DOMRectList.item(unsigned long).
    /// The indexed getter returns null beyond the end. Bracket syntax
    /// performs ordinary prototype lookup for unsupported indices.
    fn rect_list_item(
        &mut self,
        this: Val<'gc>,
        index: Option<Val<'gc>>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let length = self.rect_list_length(this)?;
        let Some(index) = index else {
            return Err(self.type_error("DOMRectList.item requires an index"));
        };
        self.with_native_roots(|vm| {
            let list = vm.root_native(this);
            let index = vm.dom_unsigned_long(index)?;
            if f64::from(index) >= length {
                return Ok(Val::null());
            }
            let list = list.get(vm);
            vm.get(list, PKey::Index(index), list)
        })
    }

    /// A fresh object with the eight `DOMRect` members. Not live.
    fn client_rect(&mut self, rect: ClientRect) -> Result<Val<'gc>, Fail<'gc>> {
        let object = self.new_object()?;
        let right = rect.x + rect.width;
        let bottom = rect.y + rect.height;
        let fields = [
            ("x", rect.x),
            ("y", rect.y),
            ("width", rect.width),
            ("height", rect.height),
            ("left", rect.x),
            ("top", rect.y),
            ("right", right),
            ("bottom", bottom),
        ];
        for (name, value) in fields {
            self.create_data_str(object, name, Val::number(value))?;
        }
        Ok(object)
    }
}
