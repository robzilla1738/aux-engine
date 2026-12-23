//! `document.getSelection()` / `window.getSelection()` and the `Selection` surface.
//!
//! Spec: Selection API §Definition, §Selection interface, and the extensions to
//! `Document` and `Window`; WHATWG DOM §5.6 supplies the `Range` stringifier.
//! The host owns the document selection (anchor, focus, and its single range);
//! this module owns the object capability, receiver branding, argument
//! conversion, and `DOMException` names. A document and its `window` share one
//! `[SameObject]` `Selection`, and `getRangeAt(0)` returns one live `Range`
//! object, so repeated calls are strictly identical as §Selection requires.
//! The live range is created through the `DomHost` range registry, which makes
//! it the same kind of object `Document.createRange()` produces: every
//! `Range` member works on it and tree mutation moves it (WHATWG DOM §5.6).
//!
//! Not installed: `extend`, `setBaseAndExtent`, `containsNode`, `modify`, and
//! `getComposedRanges`.

use ae_gc::Gc;

use super::exec_run::fail_gc;
use super::{Fail, Interp, PKey, Val};
use crate::SelectionPoint;
use crate::cell::{JsCell, KIND_DOM_SELECTION};
use crate::native::DOM_CACHE_ROOT;

const NODE_TYPE_DOCUMENT: u16 = 9;
const NODE_TYPE_DOCUMENT_TYPE: u16 = 10;
/// `primitive_id` of the `Selection` singleton.
const BRAND_SELECTION: u32 = 0;
const CACHE_SELECTION: &str = "selection";
/// Cache key of the selection's live `Range` wrapper; the value is a
/// [`KIND_DOM_RANGE`](crate::cell::KIND_DOM_RANGE) cell, so it carries the
/// host handle just like a `Document.createRange()` wrapper.
const CACHE_SELECTION_RANGE: &str = "selection.range";

impl<'gc> Interp<'gc> {
    /// The `prototype` of a global interface object installed by `install_dom`.
    fn dom_interface_proto(&mut self, name: &str) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let constructor = self.get_str(Val::from_cell(self.global), name)?;
        let prototype = self.get_str(constructor, "prototype")?;
        Ok(prototype.cell.unwrap_or(self.object_proto))
    }

    /// One cached platform object for a selection-related interface.
    ///
    /// The cache lives on the hidden `DOM_CACHE_ROOT`, so both objects outlive
    /// script garbage and keep a single JavaScript identity for the realm.
    fn dom_cached_selection_object(
        &mut self,
        key: &str,
        interface: &str,
        brand: u32,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cache = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_CACHE_ROOT)
            .map_err(fail_gc)?;
        let cached = self.get_str(Val::from_cell(cache), key)?;
        if !self.is_undefined(cached) {
            return Ok(cached);
        }
        let proto = self.dom_interface_proto(interface)?;
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_DOM_SELECTION);
            cell.set_proto(token.field(proto));
            cell.set_primitive_id(brand);
            cell
        })?;
        let value = Val::from_cell(cell);
        self.def_val(cache, &PKey::Str(key.into()), value, true, false, false)?;
        Ok(value)
    }

    /// The `Selection` singleton, `[SameObject]` for the document.
    fn dom_selection_object(&mut self) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_cached_selection_object(CACHE_SELECTION, "Selection", BRAND_SELECTION)
    }

    /// Brand-checks a `Selection` receiver (Web IDL §3.7.1).
    fn dom_selection_cell(&mut self, this: Val<'gc>) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        self.dom_selection_brand(this)
    }

    fn dom_selection_brand(&mut self, this: Val<'gc>) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.kind(cell)? != KIND_DOM_SELECTION
            || self.scope.get(cell).map_err(fail_gc)?.primitive_id() != BRAND_SELECTION
        {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(cell)
    }

    /// The document receiver for `Document.getSelection`, or the realm global
    /// for `Window.getSelection`. A bare call in strict code arrives with an
    /// `undefined` `this`, which still names the global this method lives on.
    fn dom_selection_owner(&mut self, this: Val<'gc>) -> Result<(), Fail<'gc>> {
        if self.is_undefined(this) || this.cell == Some(self.global) {
            return Ok(());
        }
        let handle = self.dom_handle(this)?;
        if self.dom_host_call(|host| host.node_type(handle))? != NODE_TYPE_DOCUMENT {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(())
    }

    /// `Document.getSelection()` and `Window.getSelection()`.
    ///
    /// Spec: Selection API §Extensions to `Document` and `Window`. The document
    /// in this realm always has a browsing context, so the answer is never null.
    pub(crate) fn dom_get_selection(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_selection_owner(this)?;
        self.dom_selection_object()
    }

    /// `Selection.anchorNode`.
    pub(crate) fn dom_selection_anchor_node(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_selection_cell(this)?;
        match self.dom_host_call(|host| host.selection_anchor())? {
            Some(point) => self.dom_wrap(point.node),
            None => Ok(Val::null()),
        }
    }

    /// `Selection.anchorOffset`; `0` for an empty selection.
    pub(crate) fn dom_selection_anchor_offset(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_selection_cell(this)?;
        let offset = self
            .dom_host_call(|host| host.selection_anchor())?
            .map_or(0, |point| point.offset);
        Ok(Val::number(f64::from(offset)))
    }

    /// `Selection.focusNode`.
    pub(crate) fn dom_selection_focus_node(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_selection_cell(this)?;
        match self.dom_host_call(|host| host.selection_focus())? {
            Some(point) => self.dom_wrap(point.node),
            None => Ok(Val::null()),
        }
    }

    /// `Selection.focusOffset`; `0` for an empty selection.
    pub(crate) fn dom_selection_focus_offset(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_selection_cell(this)?;
        let offset = self
            .dom_host_call(|host| host.selection_focus())?
            .map_or(0, |point| point.offset);
        Ok(Val::number(f64::from(offset)))
    }

    /// `Selection.isCollapsed`.
    pub(crate) fn dom_selection_is_collapsed(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_selection_cell(this)?;
        let collapsed = match self.dom_host_call(|host| host.selection_range())? {
            Some((start, end)) => start == end,
            None => true,
        };
        Ok(Val::bool(collapsed))
    }

    /// `Selection.rangeCount`; this model holds at most one range.
    pub(crate) fn dom_selection_range_count(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_selection_cell(this)?;
        let count = u32::from(self.dom_host_call(|host| host.selection_range())?.is_some());
        Ok(Val::number(f64::from(count)))
    }

    /// `Selection.type`: `"None"`, `"Caret"`, or `"Range"`.
    pub(crate) fn dom_selection_type(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_selection_cell(this)?;
        let kind = match self.dom_host_call(|host| host.selection_range())? {
            None => "None",
            Some((start, end)) if start == end => "Caret",
            Some(_) => "Range",
        };
        self.new_string(kind)
    }

    /// `Selection.direction`: `"none"`, `"forward"`, or `"backward"`.
    pub(crate) fn dom_selection_direction(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_selection_cell(this)?;
        if self.dom_host_call(|host| host.selection_range())?.is_none() {
            return self.new_string("none");
        }
        let direction = if self.dom_host_call(|host| host.selection_is_backwards())? {
            "backward"
        } else {
            "forward"
        };
        self.new_string(direction)
    }

    /// `Selection.getRangeAt(index)`; only index 0 exists.
    ///
    /// Spec: Selection API §Selection interface. A non-zero index or an empty
    /// selection is `IndexSizeError`.
    pub(crate) fn dom_selection_get_range_at(
        &mut self,
        this: Val<'gc>,
        index: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_selection_cell(this)?;
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        let index = self.selection_unsigned_long(index)?;
        if index != 0 {
            return Err(
                self.dom_exception("IndexSizeError", "the selection has no range at this index")
            );
        }
        let Some((start, end)) = self.dom_host_call(|host| host.selection_range())? else {
            return Err(self.dom_exception("IndexSizeError", "the selection is empty"));
        };
        let range = self.dom_selection_range_object()?;
        let handle = self.dom_range_handle(range)?;
        self.dom_host_call(|host| host.range_set_start(handle, start.node, start.offset))?;
        self.dom_host_call(|host| host.range_set_end(handle, end.node, end.offset))?;
        Ok(range)
    }

    /// `Selection.addRange(range)`.
    ///
    /// Spec: Selection API §Selection interface step 2: an existing range makes
    /// the call a no-op, because this model is single-range.
    pub(crate) fn dom_selection_add_range(
        &mut self,
        this: Val<'gc>,
        range: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_selection_cell(this)?;
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        let (start, end) = self.dom_range_points(range)?;
        if self.dom_host_call(|host| host.selection_range())?.is_some() {
            return Ok(Val::undef());
        }
        self.dom_host_call(|host| host.set_selection(start, end))?;
        Ok(Val::undef())
    }

    /// `Selection.removeRange(range)`; `NotFoundError` unless it is the range.
    pub(crate) fn dom_selection_remove_range(
        &mut self,
        this: Val<'gc>,
        range: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_selection_cell(this)?;
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        let (start, end) = self.dom_range_points(range)?;
        let Some((current_start, current_end)) =
            self.dom_host_call(|host| host.selection_range())?
        else {
            return Err(self.dom_exception("NotFoundError", "the selection is empty"));
        };
        if current_start != start || current_end != end {
            return Err(self.dom_exception(
                "NotFoundError",
                "the range is not associated with the selection",
            ));
        }
        self.dom_host_call(|host| host.clear_selection())?;
        Ok(Val::undef())
    }

    /// `Selection.removeAllRanges()` and its `empty()` alias.
    pub(crate) fn dom_selection_remove_all_ranges(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_selection_cell(this)?;
        self.dom_host_call(|host| host.clear_selection())?;
        Ok(Val::undef())
    }

    /// `Selection.collapse(node, offset)` and its `setPosition` alias.
    ///
    /// Spec: Selection API §Selection interface. A null node empties the
    /// selection; a doctype is `InvalidNodeTypeError`; a node outside this
    /// document aborts without changing the selection.
    pub(crate) fn dom_selection_collapse(
        &mut self,
        this: Val<'gc>,
        node: Val<'gc>,
        offset: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_selection_cell(this)?;
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        if self.is_null(node) || self.is_undefined(node) {
            self.dom_host_call(|host| host.clear_selection())?;
            return Ok(Val::undef());
        }
        let handle = self.dom_handle(node)?;
        if self.dom_host_call(|host| host.node_type(handle))? == NODE_TYPE_DOCUMENT_TYPE {
            return Err(self.dom_exception(
                "InvalidNodeTypeError",
                "a DocumentType cannot be a selection boundary",
            ));
        }
        let offset = if arg_count < 2 {
            0
        } else {
            self.selection_offset_argument(offset)?
        };
        let document = self.dom_host_call(|host| Ok(host.handle_of_document()))?;
        if !self.dom_host_call(|host| host.contains(document, handle))? {
            return Ok(Val::undef());
        }
        let point = SelectionPoint {
            node: handle,
            offset,
        };
        self.dom_host_call(|host| host.set_selection(point, point))?;
        Ok(Val::undef())
    }

    /// `Selection.extend(node, offset)` (Selection API §5.2).
    ///
    /// The anchor stays put and the focus moves; `set_selection` re-derives the
    /// direction. With no anchor yet the point becomes both ends.
    pub(crate) fn dom_selection_extend(
        &mut self,
        this: Val<'gc>,
        node: Val<'gc>,
        offset: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_selection_cell(this)?;
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        let handle = self.dom_handle(node)?;
        if self.dom_host_call(|host| host.node_type(handle))? == NODE_TYPE_DOCUMENT_TYPE {
            return Err(self.dom_exception(
                "InvalidNodeTypeError",
                "a DocumentType cannot be a selection boundary",
            ));
        }
        let offset = if arg_count < 2 {
            0
        } else {
            self.selection_offset_argument(offset)?
        };
        let point = SelectionPoint {
            node: handle,
            offset,
        };
        let anchor = self.dom_host_call(|host| host.selection_anchor())?;
        match anchor {
            Some(anchor) => self.dom_host_call(|host| host.set_selection(anchor, point))?,
            None => self.dom_host_call(|host| host.set_selection(point, point))?,
        }
        Ok(Val::undef())
    }

    /// `Selection.collapseToStart()` / `collapseToEnd()`.
    pub(crate) fn dom_selection_collapse_to(
        &mut self,
        this: Val<'gc>,
        to_start: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_selection_cell(this)?;
        if self.dom_host_call(|host| host.selection_range())?.is_none() {
            return Err(self.dom_exception("InvalidStateError", "the selection is empty"));
        }
        self.dom_host_call(|host| host.collapse_selection(to_start))?;
        Ok(Val::undef())
    }

    /// `Selection.selectAllChildren(node)`.
    ///
    /// Spec: Selection API §Selection interface: a doctype is
    /// `InvalidNodeTypeError`, and a node outside this document aborts.
    pub(crate) fn dom_selection_select_all_children(
        &mut self,
        this: Val<'gc>,
        node: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_selection_cell(this)?;
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        let handle = self.dom_handle(node)?;
        if self.dom_host_call(|host| host.node_type(handle))? == NODE_TYPE_DOCUMENT_TYPE {
            return Err(
                self.dom_exception("InvalidNodeTypeError", "a DocumentType cannot be selected")
            );
        }
        let document = self.dom_host_call(|host| Ok(host.handle_of_document()))?;
        if !self.dom_host_call(|host| host.contains(document, handle))? {
            return Ok(Val::undef());
        }
        self.dom_host_call(|host| host.select_all_children(handle))?;
        Ok(Val::undef())
    }

    /// `Selection.containsNode(node, allowPartialContainment = false)`.
    ///
    /// Spec: Selection API §Selection interface. Returns `false` when empty or
    /// outside the document tree; when `allowPartialContainment` is `true`,
    /// checks intersection via `Range.intersectsNode`.
    pub(crate) fn dom_selection_contains_node(
        &mut self,
        this: Val<'gc>,
        node: Val<'gc>,
        allow_partial: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_selection_cell(this)?;
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        let handle = self.dom_handle(node)?;
        let partial = if arg_count >= 2 {
            self.to_boolean(allow_partial)?
        } else {
            false
        };
        let Some(range) = self.dom_host_call(|host| host.selection_range_handle())? else {
            return Ok(Val::bool(false));
        };
        let document = self.dom_host_call(|host| Ok(host.handle_of_document()))?;
        if !self.dom_host_call(|host| host.contains(document, handle))? {
            return Ok(Val::bool(false));
        }
        if partial {
            let intersects =
                self.dom_host_call(|host| host.range_intersects_node(range, handle))?;
            return Ok(Val::bool(intersects));
        }
        let Some(parent) = self.dom_host_call(|host| host.parent(handle))? else {
            return Ok(Val::bool(false));
        };
        let children = self.dom_host_call(|host| host.child_nodes(parent))?;
        let Some(index) = children.iter().position(|&c| c == handle) else {
            return Ok(Val::bool(false));
        };
        let start_cmp =
            self.dom_host_call(|host| host.range_compare_point(range, parent, index as u32))?;
        let end_cmp =
            self.dom_host_call(|host| host.range_compare_point(range, parent, (index + 1) as u32))?;
        Ok(Val::bool(start_cmp == 0 && end_cmp == 0))
    }

    /// `Selection.setBaseAndExtent(anchorNode, anchorOffset, focusNode, focusOffset)`.
    ///
    /// Spec: Selection API §Selection interface.
    pub(crate) fn dom_selection_set_base_and_extent(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_selection_cell(this)?;
        if args.len() < 4 {
            return Err(self.type_error(&format!(
                "4 arguments required, but only {} present",
                args.len()
            )));
        }
        let anchor_handle = self.dom_handle(args[0])?;
        let focus_handle = self.dom_handle(args[2])?;
        if self.dom_host_call(|host| host.node_type(anchor_handle))? == NODE_TYPE_DOCUMENT_TYPE
            || self.dom_host_call(|host| host.node_type(focus_handle))? == NODE_TYPE_DOCUMENT_TYPE
        {
            return Err(self.dom_exception(
                "InvalidNodeTypeError",
                "a DocumentType cannot be a selection boundary",
            ));
        }
        let anchor_offset = self.selection_unsigned_long(args[1])?;
        let focus_offset = self.selection_unsigned_long(args[3])?;
        let anchor_len = self.selection_node_length(anchor_handle)?;
        let focus_len = self.selection_node_length(focus_handle)?;
        if anchor_offset > anchor_len || focus_offset > focus_len {
            return Err(self.dom_exception("IndexSizeError", "offset exceeds node length"));
        }
        let document = self.dom_host_call(|host| Ok(host.handle_of_document()))?;
        if !self.dom_host_call(|host| host.contains(document, anchor_handle))?
            || !self.dom_host_call(|host| host.contains(document, focus_handle))?
        {
            return Ok(Val::undef());
        }
        self.dom_host_call(|host| {
            host.set_selection(
                SelectionPoint {
                    node: anchor_handle,
                    offset: anchor_offset,
                },
                SelectionPoint {
                    node: focus_handle,
                    offset: focus_offset,
                },
            )
        })?;
        Ok(Val::undef())
    }

    /// `Selection.modify(alter, direction, granularity)`.
    ///
    /// Spec: Selection API §Selection interface. Validates optional string
    /// arguments and applies character/document boundary adjustments on the
    /// current selection range.
    pub(crate) fn dom_selection_modify(
        &mut self,
        this: Val<'gc>,
        alter: Val<'gc>,
        direction: Val<'gc>,
        granularity: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_selection_cell(this)?;
        let alter_s = if self.is_undefined(alter) {
            "none".to_owned()
        } else {
            self.to_string(alter)?
        };
        let direction_s = if self.is_undefined(direction) {
            "none".to_owned()
        } else {
            self.to_string(direction)?
        };
        let granularity_s = if self.is_undefined(granularity) {
            "none".to_owned()
        } else {
            self.to_string(granularity)?
        };
        let Some((anchor, focus)) = self.dom_host_call(|host| host.selection_range())? else {
            return Ok(Val::undef());
        };
        let is_forward = matches!(
            direction_s.to_ascii_lowercase().as_str(),
            "forward" | "right"
        );
        let is_backward = matches!(
            direction_s.to_ascii_lowercase().as_str(),
            "backward" | "left"
        );
        if !is_forward && !is_backward {
            return Ok(Val::undef());
        }
        let max_len = self.selection_node_length(focus.node)?;
        let next_offset = match granularity_s.to_ascii_lowercase().as_str() {
            "character" => {
                if is_forward {
                    focus.offset.saturating_add(1).min(max_len)
                } else {
                    focus.offset.saturating_sub(1)
                }
            }
            "lineboundary" | "documentboundary" | "document" | "line" => {
                if is_forward {
                    max_len
                } else {
                    0
                }
            }
            _ => return Ok(Val::undef()),
        };
        let next_focus = SelectionPoint {
            node: focus.node,
            offset: next_offset,
        };
        match alter_s.to_ascii_lowercase().as_str() {
            "move" => self.dom_host_call(|host| host.set_selection(next_focus, next_focus))?,
            "extend" => self.dom_host_call(|host| host.set_selection(anchor, next_focus))?,
            _ => {}
        }
        Ok(Val::undef())
    }

    /// `Selection.getComposedRanges(options)`.
    ///
    /// Spec: Selection API §Selection interface. Returns an array containing a
    /// `StaticRange` mirroring the current selection, or an empty array.
    pub(crate) fn dom_selection_get_composed_ranges(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_selection_cell(this)?;
        let arr = self.new_array()?;
        let Some((start, end)) = self.dom_host_call(|host| host.selection_range())? else {
            return Ok(arr);
        };
        let proto = self
            .scope
            .handle_from_named_root::<JsCell>(crate::native::DOM_STATIC_RANGE_PROTO_ROOT)
            .map_err(fail_gc)?;
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(crate::cell::KIND_DOM_STATIC_RANGE);
            cell.set_proto(token.field(proto));
            cell.extra_mut().set_keys(vec![
                start.node.to_string(),
                start.offset.to_string(),
                end.node.to_string(),
                end.offset.to_string(),
            ]);
            cell
        })?;
        self.set(arr, PKey::Str("0".into()), Val::from_cell(cell), arr, true)?;
        Ok(arr)
    }

    /// Length of a node for selection boundary checks (UTF-16 units for text).
    fn selection_node_length(&mut self, handle: u64) -> Result<u32, Fail<'gc>> {
        let node_type = self.dom_host_call(|host| host.node_type(handle))?;
        if matches!(node_type, 3 | 4 | 7 | 8) {
            let text = self.dom_host_call(|host| host.text_content(handle))?;
            Ok(text.encode_utf16().count() as u32)
        } else {
            let children = self.dom_host_call(|host| host.child_nodes(handle))?;
            Ok(children.len() as u32)
        }
    }

    /// `Selection.deleteFromDocument()`; an empty selection is a no-op.
    pub(crate) fn dom_selection_delete_from_document(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_selection_cell(this)?;
        if self.dom_host_call(|host| host.selection_range())?.is_none() {
            return Ok(Val::undef());
        }
        self.dom_host_call(|host| host.delete_selection_contents())?;
        Ok(Val::undef())
    }

    /// The `Selection` stringifier: the selected text, or `""`.
    pub(crate) fn dom_selection_to_string(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_selection_cell(this)?;
        let text = self.dom_host_call(|host| host.selection_string())?;
        self.new_string(&text)
    }

    /// The selection's live `Range` wrapper, created on first use.
    ///
    /// Spec: Selection API §Selection interface: `getRangeAt(0)` returns the
    /// range associated with the selection, and repeated calls return the same
    /// object. The range is a real host live range (WHATWG DOM §5.6), so tree
    /// mutation and every `Range` member behave exactly as they do for
    /// `document.createRange()`.
    fn dom_selection_range_object(&mut self) -> Result<Val<'gc>, Fail<'gc>> {
        let cache = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_CACHE_ROOT)
            .map_err(fail_gc)?;
        // Prefer the live range that backs the selection, so the returned wrapper
        // sees later mutations exactly like the spec's live range. The cached
        // wrapper is only reusable while the selection still holds its range.
        let live = self.dom_host_call(|host| host.selection_range_handle())?;
        let cached = self.get_str(Val::from_cell(cache), CACHE_SELECTION_RANGE)?;
        if !self.is_undefined(cached) {
            match live {
                None => return Ok(cached),
                Some(live) => {
                    if self
                        .dom_range_handle(cached)
                        .is_ok_and(|handle| handle == live)
                    {
                        return Ok(cached);
                    }
                }
            }
        }
        let handle = match live {
            Some(handle) => handle,
            None => {
                let document = self.dom_host_call(|host| Ok(host.handle_of_document()))?;
                self.dom_host_call(|host| host.create_range(document))?
            }
        };
        let value = self.dom_wrap_range(handle)?;
        self.def_val(
            cache,
            &PKey::Str(CACHE_SELECTION_RANGE.into()),
            value,
            true,
            false,
            false,
        )?;
        Ok(value)
    }

    /// The host handle of a `Range` receiver, with the Web IDL brand check.
    fn dom_range_handle(&mut self, this: Val<'gc>) -> Result<u64, Fail<'gc>> {
        self.dom_range_id(this)
    }

    /// The boundary points of a `Range` receiver, read back from the host.
    fn dom_range_points(
        &mut self,
        this: Val<'gc>,
    ) -> Result<(SelectionPoint, SelectionPoint), Fail<'gc>> {
        let handle = self.dom_range_handle(this)?;
        let start_node = self.dom_host_call(|host| host.range_start_container(handle))?;
        let start_offset = self.dom_host_call(|host| host.range_start_offset(handle))?;
        let end_node = self.dom_host_call(|host| host.range_end_container(handle))?;
        let end_offset = self.dom_host_call(|host| host.range_end_offset(handle))?;
        Ok((
            SelectionPoint {
                node: start_node,
                offset: start_offset,
            },
            SelectionPoint {
                node: end_node,
                offset: end_offset,
            },
        ))
    }

    /// Web IDL `unsigned long` conversion (WHATWG Web IDL §3.2.7).
    fn selection_unsigned_long(&mut self, value: Val<'gc>) -> Result<u32, Fail<'gc>> {
        let number = self.to_number(value)?;
        if !number.is_finite() {
            return Ok(0);
        }
        let modulo = number.trunc() % 4_294_967_296.0;
        let positive = if modulo < 0.0 {
            modulo + 4_294_967_296.0
        } else {
            modulo
        };
        // `positive` is an integer in `[0, 2^32)`, so the cast cannot saturate.
        Ok(positive as u32)
    }

    /// An `unsigned long` argument with the Web IDL `= 0` default.
    fn selection_offset_argument(&mut self, value: Val<'gc>) -> Result<u32, Fail<'gc>> {
        if self.is_undefined(value) {
            return Ok(0);
        }
        self.selection_unsigned_long(value)
    }
}
