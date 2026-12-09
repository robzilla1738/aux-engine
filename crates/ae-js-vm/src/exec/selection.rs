//! `document.getSelection()` / `window.getSelection()` and the `Selection` surface.
//!
//! Spec: Selection API §Definition, §Selection interface, and the extensions to
//! `Document` and `Window`; WHATWG DOM §5.6 supplies the `Range` stringifier.
//! The host owns the document selection (anchor, focus, and its single range);
//! this module owns the object capability, receiver branding, argument
//! conversion, and `DOMException` names. A document and its `window` share one
//! `[SameObject]` `Selection`, and `getRangeAt(0)` returns one cached `Range`
//! object, so repeated calls are strictly identical as §Selection requires.
//! The cached `Range` snapshots the host boundaries it was read from.
//!
//! Not installed: `extend`, `setBaseAndExtent`, `containsNode`, `modify`,
//! `getComposedRanges`, and the `Range` constructor. `document.createRange()` is
//! a later lane, so the only `Range` this realm produces is the selection's own.

use ae_gc::Gc;

use super::exec_run::fail_gc;
use super::{Fail, Interp, PKey, Val, host};
use crate::SelectionPoint;
use crate::cell::{JsCell, KIND_DOM_SELECTION};
use crate::native::DOM_CACHE_ROOT;

const NODE_TYPE_DOCUMENT: u16 = 9;
const NODE_TYPE_DOCUMENT_TYPE: u16 = 10;
/// `primitive_id` of the `Selection` singleton.
const BRAND_SELECTION: u32 = 0;
/// `primitive_id` of the cached `Range` object.
const BRAND_RANGE: u32 = 1;
const CACHE_SELECTION: &str = "selection";
const CACHE_RANGE: &str = "range";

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
            cell.proto = token.field(proto);
            cell.primitive_id = brand;
            cell
        })?;
        let value = Val::from_cell(cell);
        self.def_val(cache, &PKey::Str(key.to_owned()), value, true, false, false)?;
        Ok(value)
    }

    /// The `Selection` singleton, `[SameObject]` for the document.
    fn dom_selection_object(&mut self) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_cached_selection_object(CACHE_SELECTION, "Selection", BRAND_SELECTION)
    }

    /// The cached `Range` object returned by `getRangeAt(0)`.
    fn dom_range_object(&mut self) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_cached_selection_object(CACHE_RANGE, "Range", BRAND_RANGE)
    }

    /// Brand-checks a `Selection` receiver (Web IDL §3.7.1).
    fn dom_selection_cell(&mut self, this: Val<'gc>) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        self.dom_selection_brand(this, BRAND_SELECTION)
    }

    /// Brand-checks the cached `Range` receiver.
    fn dom_range_cell(&mut self, this: Val<'gc>) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        self.dom_selection_brand(this, BRAND_RANGE)
    }

    fn dom_selection_brand(
        &mut self,
        this: Val<'gc>,
        brand: u32,
    ) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.kind(cell)? != KIND_DOM_SELECTION
            || self.scope.get(cell).map_err(fail_gc)?.primitive_id != brand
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
        let range = self.dom_range_object()?;
        let Some(cell) = range.cell else {
            return Err(host("the Range wrapper is not an object"));
        };
        self.dom_set_range_points(cell, start, end)?;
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

    /// `Range.startContainer`.
    pub(crate) fn dom_range_start_container(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let (start, _) = self.dom_range_points(this)?;
        self.dom_wrap(start.node)
    }

    /// `Range.startOffset`.
    pub(crate) fn dom_range_start_offset(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let (start, _) = self.dom_range_points(this)?;
        Ok(Val::number(f64::from(start.offset)))
    }

    /// `Range.endContainer`.
    pub(crate) fn dom_range_end_container(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let (_, end) = self.dom_range_points(this)?;
        self.dom_wrap(end.node)
    }

    /// `Range.endOffset`.
    pub(crate) fn dom_range_end_offset(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let (_, end) = self.dom_range_points(this)?;
        Ok(Val::number(f64::from(end.offset)))
    }

    /// `Range.collapsed`.
    pub(crate) fn dom_range_collapsed(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let (start, end) = self.dom_range_points(this)?;
        Ok(Val::bool(start == end))
    }

    /// The `Range` stringifier.
    ///
    /// Spec: WHATWG DOM §5.6.
    pub(crate) fn dom_range_to_string(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let (start, end) = self.dom_range_points(this)?;
        let text = self.dom_host_call(|host| host.range_string(start, end))?;
        self.new_string(&text)
    }

    /// The four boundary fields of the cached `Range` snapshot.
    fn dom_range_points(
        &mut self,
        this: Val<'gc>,
    ) -> Result<(SelectionPoint, SelectionPoint), Fail<'gc>> {
        let cell = self.dom_range_cell(this)?;
        let keys = self.scope.get(cell).map_err(fail_gc)?.keys.clone();
        if keys.len() < 4 {
            return Err(host("the Range lost its boundary points"));
        }
        let start_node = keys[0]
            .parse::<u64>()
            .map_err(|_| host("the Range start node is corrupt"))?;
        let start_offset = keys[1]
            .parse::<u32>()
            .map_err(|_| host("the Range start offset is corrupt"))?;
        let end_node = keys[2]
            .parse::<u64>()
            .map_err(|_| host("the Range end node is corrupt"))?;
        let end_offset = keys[3]
            .parse::<u32>()
            .map_err(|_| host("the Range end offset is corrupt"))?;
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

    /// Stores a boundary pair on the cached `Range` object.
    fn dom_set_range_points(
        &mut self,
        cell: Gc<'gc, JsCell>,
        start: SelectionPoint,
        end: SelectionPoint,
    ) -> Result<(), Fail<'gc>> {
        self.scope
            .mutate_cell(cell, |object, _| {
                object.keys.clear();
                object.keys.push(start.node.to_string());
                object.keys.push(start.offset.to_string());
                object.keys.push(end.node.to_string());
                object.keys.push(end.offset.to_string());
            })
            .map_err(fail_gc)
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
