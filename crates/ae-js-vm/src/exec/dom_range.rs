//! Host-backed `Range` and `StaticRange` wrappers (WHATWG DOM §5.6, §5.7).
//!
//! A `Range` wrapper is a [`KIND_DOM_RANGE`] cell whose `text` holds the packed
//! live-range handle as decimal, exactly like a node wrapper holds its node
//! handle: an owned string, so it is GC-safe and exact for the whole `u64`
//! range. The wrapper is cached by that handle in [`DOM_RANGE_CACHE_ROOT`], so
//! one live range keeps one JavaScript identity while `cloneRange` and a second
//! `document.createRange()` are different objects. The host owns the live-range
//! registry, so a released handle is a host `NotFoundError` rather than a VM
//! guess.
//!
//! A `StaticRange` wrapper is a [`KIND_DOM_STATIC_RANGE`] cell that stores its
//! four constructor values as decimal strings in `keys`. It deliberately never
//! joins the live registry: §5.5 says a `StaticRange` keeps the points it was
//! built with, so tree mutation does not move them.
//!
//! `Range.prototype.toString` is the §5.6 stringifier, and
//! `Symbol.toStringTag` is installed per §5.6 and §5.7 so
//! `Object.prototype.toString` reports `[object Range]`.
//!
//! `cloneContents`, `extractContents`, and `surroundContents` return the
//! `DocumentFragment` handle from the host; [`Interp::dom_wrap`] then gives it
//! the ordinary fragment prototype, so `appendChild`, `innerHTML`, and the
//! selector queries work on it unchanged.

use super::exec_run::fail_gc;
use super::{Fail, Interp, PKey, Val, host};
use crate::cell::{JsCell, KIND_DOM_ATTR, KIND_DOM_RANGE, KIND_DOM_STATIC_RANGE};
use crate::native::{DOM_RANGE_CACHE_ROOT, DOM_RANGE_PROTO_ROOT, DOM_STATIC_RANGE_PROTO_ROOT};
use ae_gc::Gc;

const NODE_TYPE_DOCUMENT_TYPE: u16 = 10;

/// The four constructor members of `StaticRangeInit` (WHATWG DOM §5.7).
const STATIC_RANGE_START_CONTAINER: &str = "startContainer";
const STATIC_RANGE_START_OFFSET: &str = "startOffset";
const STATIC_RANGE_END_CONTAINER: &str = "endContainer";
const STATIC_RANGE_END_OFFSET: &str = "endOffset";

/// The `how` argument of `Range.compareBoundaryPoints` (WHATWG DOM §5.6).
///
/// These match the interface constants `Range.START_TO_START` (0),
/// `START_TO_END` (1), `END_TO_END` (2), and `END_TO_START` (3).
const COMPARE_HOWS: [(u16, &str); 4] = [
    (0, "START_TO_START"),
    (1, "START_TO_END"),
    (2, "END_TO_END"),
    (3, "END_TO_START"),
];

impl<'gc> Interp<'gc> {
    /// Wraps a live-range handle, returning the cached wrapper when one exists.
    ///
    /// Spec: WHATWG DOM §5.6: `Range` is an interface platform object. Identity
    /// is per live range, so two `createRange()` calls stay distinct while the
    /// same handle always answers the same object.
    pub(crate) fn dom_wrap_range(&mut self, handle: u64) -> Result<Val<'gc>, Fail<'gc>> {
        let cache = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_RANGE_CACHE_ROOT)
            .map_err(fail_gc)?;
        let key = format!("r{handle}");
        let cached = self.get_str(Val::from_cell(cache), &key)?;
        if !self.is_undefined(cached) {
            return Ok(cached);
        }
        let proto = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_RANGE_PROTO_ROOT)
            .map_err(fail_gc)?;
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_DOM_RANGE);
            cell.set_proto(token.field(proto));
            cell.set_text(handle.to_string());
            cell
        })?;
        let value = Val::from_cell(cell);
        self.def_val(cache, &PKey::Str(key.into()), value, true, false, false)?;
        Ok(value)
    }

    /// The live-range handle of a `Range` receiver, with the Web IDL brand check.
    pub(crate) fn dom_range_id(&mut self, this: Val<'gc>) -> Result<u64, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.kind(cell)? != KIND_DOM_RANGE {
            return Err(self.type_error("Illegal invocation"));
        }
        let text = self.scope.get(cell).map_err(fail_gc)?.text().to_owned();
        text.parse::<u64>()
            .map_err(|_| host("Range wrapper holds a corrupt handle"))
    }

    /// `Document.createRange()` (WHATWG DOM §5.6).
    pub(crate) fn dom_create_range(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let document = self.dom_document_handle(this)?;
        let handle = self.dom_host_call(|host| host.create_range(document))?;
        self.dom_wrap_range(handle)
    }

    /// `new Range()` (WHATWG DOM §5.6, the `constructor()` member).
    ///
    /// Web IDL §3.7.1: calling the interface object without `new` is
    /// `TypeError: Illegal constructor`. With `new`, the range starts collapsed
    /// at `(document, 0)`, exactly like `Document.createRange()`.
    pub(crate) fn dom_range_constructor(
        &mut self,
        new_target: Val<'gc>,
        construct: bool,
        name: &str,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !construct {
            return Err(self.type_error(&format!("Constructor {name} requires 'new'")));
        }
        let document = self.dom_host_call(|host| Ok(host.handle_of_document()))?;
        let handle = self.dom_host_call(|host| host.create_range(document))?;
        let range = self.dom_wrap_range(handle)?;
        crate::native::apply_new_target(self, range, new_target)
    }

    /// `Range.startContainer` (WHATWG DOM §5.3). An `Attr`-rooted range
    /// answers its stored `Attr` node (whatwg/dom#607).
    pub(crate) fn dom_range_start_container(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if self.dom_range_is_attr_rooted(this)? {
            return self.dom_range_attr_node(this);
        }
        let range = self.dom_range_id(this)?;
        let node = self.dom_host_call(|host| host.range_start_container(range))?;
        self.dom_wrap(node)
    }

    /// `AbstractRange.startOffset` dispatch over live and static ranges.
    pub(crate) fn dom_abstract_range_start_offset(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if self.dom_abstract_range_kind(this)? {
            self.dom_range_start_offset(this)
        } else {
            self.dom_static_range_start_offset(this)
        }
    }

    /// `AbstractRange.endOffset` dispatch over live and static ranges.
    pub(crate) fn dom_abstract_range_end_offset(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if self.dom_abstract_range_kind(this)? {
            self.dom_range_end_offset(this)
        } else {
            self.dom_static_range_end_offset(this)
        }
    }

    /// `AbstractRange.collapsed` dispatch over live and static ranges.
    pub(crate) fn dom_abstract_range_collapsed(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if self.dom_abstract_range_kind(this)? {
            self.dom_range_collapsed(this)
        } else {
            self.dom_static_range_collapsed(this)
        }
    }

    /// `NodeRange.startContainer` dispatch.
    pub(crate) fn dom_node_range_start_container(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if self.dom_abstract_range_kind(this)? {
            self.dom_range_start_container(this)
        } else {
            self.dom_static_range_start_container(this)
        }
    }

    /// `NodeRange.endContainer` dispatch.
    pub(crate) fn dom_node_range_end_container(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if self.dom_abstract_range_kind(this)? {
            self.dom_range_end_container(this)
        } else {
            self.dom_static_range_end_container(this)
        }
    }

    /// Classifies an `AbstractRange` receiver: `true` for a live `Range`,
    /// `false` for a `StaticRange`; any other value is an illegal invocation.
    fn dom_abstract_range_kind(&mut self, this: Val<'gc>) -> Result<bool, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        match self.kind(cell)? {
            KIND_DOM_RANGE => Ok(true),
            KIND_DOM_STATIC_RANGE => Ok(false),
            _ => Err(self.type_error("Illegal invocation")),
        }
    }

    /// `Range.startOffset` (WHATWG DOM §5.3).
    pub(crate) fn dom_range_start_offset(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        if self.dom_range_is_attr_rooted(this)? {
            return Ok(Val::number(0.0));
        }
        let range = self.dom_range_id(this)?;
        let offset = self.dom_host_call(|host| host.range_start_offset(range))?;
        Ok(Val::number(f64::from(offset)))
    }

    /// `Range.endContainer` (WHATWG DOM §5.3). An `Attr`-rooted range answers
    /// its stored `Attr` node.
    pub(crate) fn dom_range_end_container(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if self.dom_range_is_attr_rooted(this)? {
            return self.dom_range_attr_node(this);
        }
        let range = self.dom_range_id(this)?;
        let node = self.dom_host_call(|host| host.range_end_container(range))?;
        self.dom_wrap(node)
    }

    /// `Range.endOffset` (WHATWG DOM §5.3).
    pub(crate) fn dom_range_end_offset(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        if self.dom_range_is_attr_rooted(this)? {
            return Ok(Val::number(0.0));
        }
        let range = self.dom_range_id(this)?;
        let offset = self.dom_host_call(|host| host.range_end_offset(range))?;
        Ok(Val::number(f64::from(offset)))
    }

    /// `Range.collapsed` (WHATWG DOM §5.3). An `Attr`-rooted range is always
    /// collapsed at `(attr, 0)`.
    pub(crate) fn dom_range_collapsed(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        if self.dom_range_is_attr_rooted(this)? {
            return Ok(Val::bool(true));
        }
        let range = self.dom_range_id(this)?;
        let collapsed = self.dom_host_call(|host| host.range_collapsed(range))?;
        Ok(Val::bool(collapsed))
    }

    /// `Range.commonAncestorContainer` (WHATWG DOM §5.6). An `Attr`-rooted
    /// range answers the `Attr` node itself.
    pub(crate) fn dom_range_common_ancestor(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if self.dom_range_is_attr_rooted(this)? {
            return self.dom_range_attr_node(this);
        }
        let range = self.dom_range_id(this)?;
        let node = self.dom_host_call(|host| host.range_common_ancestor(range))?;
        self.dom_wrap(node)
    }

    /// `Range.setStart(node, offset)` (WHATWG DOM §5.6). An `Attr` node is a
    /// valid boundary at offset 0 only; anything past its length (0) is an
    /// `IndexSizeError` (whatwg/dom#607).
    pub(crate) fn dom_range_set_start(
        &mut self,
        this: Val<'gc>,
        node: Val<'gc>,
        offset: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let range = self.dom_range_id(this)?;
        if self.dom_range_attr_cell(node)?.is_some() {
            let offset = self.dom_unsigned_long(offset)?;
            if offset != 0 {
                return Err(self.dom_exception(
                    "IndexSizeError",
                    "The offset is larger than the Attr node's length",
                ));
            }
            self.dom_range_root_at_attr(this, node)?;
            return Ok(Val::undef());
        }
        let node = self.dom_node_argument(node)?;
        let offset = self.dom_unsigned_long(offset)?;
        self.dom_range_unroot_attr(this)?;
        self.dom_host_call(|host| host.range_set_start(range, node, offset))?;
        Ok(Val::undef())
    }

    /// `Range.setEnd(node, offset)` (WHATWG DOM §5.6). Same `Attr` rule as
    /// [`Self::dom_range_set_start`].
    pub(crate) fn dom_range_set_end(
        &mut self,
        this: Val<'gc>,
        node: Val<'gc>,
        offset: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let range = self.dom_range_id(this)?;
        if self.dom_range_attr_cell(node)?.is_some() {
            let offset = self.dom_unsigned_long(offset)?;
            if offset != 0 {
                return Err(self.dom_exception(
                    "IndexSizeError",
                    "The offset is larger than the Attr node's length",
                ));
            }
            self.dom_range_root_at_attr(this, node)?;
            return Ok(Val::undef());
        }
        let node = self.dom_node_argument(node)?;
        let offset = self.dom_unsigned_long(offset)?;
        self.dom_range_unroot_attr(this)?;
        self.dom_host_call(|host| host.range_set_end(range, node, offset))?;
        Ok(Val::undef())
    }

    /// `Range.setStartBefore(node)` (WHATWG DOM §5.6). An `Attr` node has no
    /// parent, so this is an `InvalidNodeTypeError` (whatwg/dom#607).
    pub(crate) fn dom_range_set_start_before(
        &mut self,
        this: Val<'gc>,
        node: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let range = self.dom_range_id(this)?;
        if self.dom_range_attr_cell(node)?.is_some() {
            return Err(self.dom_exception("InvalidNodeTypeError", "An Attr node has no parent"));
        }
        let node = self.dom_node_argument(node)?;
        self.dom_range_unroot_attr(this)?;
        self.dom_host_call(|host| host.range_set_start_before(range, node))?;
        Ok(Val::undef())
    }

    /// `Range.setStartAfter(node)` (WHATWG DOM §5.6). Same `Attr` rule as
    /// [`Self::dom_range_set_start_before`].
    pub(crate) fn dom_range_set_start_after(
        &mut self,
        this: Val<'gc>,
        node: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let range = self.dom_range_id(this)?;
        if self.dom_range_attr_cell(node)?.is_some() {
            return Err(self.dom_exception("InvalidNodeTypeError", "An Attr node has no parent"));
        }
        let node = self.dom_node_argument(node)?;
        self.dom_range_unroot_attr(this)?;
        self.dom_host_call(|host| host.range_set_start_after(range, node))?;
        Ok(Val::undef())
    }

    /// `Range.setEndBefore(node)` (WHATWG DOM §5.6). Same `Attr` rule as
    /// [`Self::dom_range_set_start_before`].
    pub(crate) fn dom_range_set_end_before(
        &mut self,
        this: Val<'gc>,
        node: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let range = self.dom_range_id(this)?;
        if self.dom_range_attr_cell(node)?.is_some() {
            return Err(self.dom_exception("InvalidNodeTypeError", "An Attr node has no parent"));
        }
        let node = self.dom_node_argument(node)?;
        self.dom_range_unroot_attr(this)?;
        self.dom_host_call(|host| host.range_set_end_before(range, node))?;
        Ok(Val::undef())
    }

    /// `Range.setEndAfter(node)` (WHATWG DOM §5.6). Same `Attr` rule as
    /// [`Self::dom_range_set_start_before`].
    pub(crate) fn dom_range_set_end_after(
        &mut self,
        this: Val<'gc>,
        node: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let range = self.dom_range_id(this)?;
        if self.dom_range_attr_cell(node)?.is_some() {
            return Err(self.dom_exception("InvalidNodeTypeError", "An Attr node has no parent"));
        }
        let node = self.dom_node_argument(node)?;
        self.dom_range_unroot_attr(this)?;
        self.dom_host_call(|host| host.range_set_end_after(range, node))?;
        Ok(Val::undef())
    }

    /// `Range.collapse(toStart = false)` (WHATWG DOM §5.6). An `Attr`-rooted
    /// range is already collapsed, so this is a no-op.
    pub(crate) fn dom_range_collapse(
        &mut self,
        this: Val<'gc>,
        to_start: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if self.dom_range_is_attr_rooted(this)? {
            return Ok(Val::undef());
        }
        let range = self.dom_range_id(this)?;
        let to_start = self.to_boolean(to_start)?;
        self.dom_host_call(|host| host.range_collapse(range, to_start))?;
        Ok(Val::undef())
    }

    /// `Range.selectNode(node)` (WHATWG DOM §5.6). An `Attr` node has no
    /// parent, so this is an `InvalidNodeTypeError`.
    pub(crate) fn dom_range_select_node(
        &mut self,
        this: Val<'gc>,
        node: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let range = self.dom_range_id(this)?;
        if self.dom_range_attr_cell(node)?.is_some() {
            return Err(self.dom_exception("InvalidNodeTypeError", "An Attr node has no parent"));
        }
        let node = self.dom_node_argument(node)?;
        self.dom_range_unroot_attr(this)?;
        self.dom_host_call(|host| host.range_select_node(range, node))?;
        Ok(Val::undef())
    }

    /// `Range.selectNodeContents(node)` (WHATWG DOM §5.6). Over an `Attr`
    /// node this selects the empty `(attr, 0)` range rooted at the `Attr`.
    pub(crate) fn dom_range_select_node_contents(
        &mut self,
        this: Val<'gc>,
        node: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let range = self.dom_range_id(this)?;
        if self.dom_range_attr_cell(node)?.is_some() {
            self.dom_range_root_at_attr(this, node)?;
            return Ok(Val::undef());
        }
        let node = self.dom_node_argument(node)?;
        self.dom_range_unroot_attr(this)?;
        self.dom_host_call(|host| host.range_select_node_contents(range, node))?;
        Ok(Val::undef())
    }

    /// `Range.comparePoint(node, offset)` (WHATWG DOM §5.6): -1, 0, or 1.
    /// An `Attr` node's root is itself, so a point there never shares a
    /// document-rooted range's root (`WrongDocumentError`); inside the same
    /// `Attr`-rooted range only offset 0 is in bounds.
    pub(crate) fn dom_range_compare_point(
        &mut self,
        this: Val<'gc>,
        node: Val<'gc>,
        offset: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let range = self.dom_range_id(this)?;
        if self.dom_range_attr_cell(node)?.is_some() {
            let offset = self.dom_unsigned_long(offset)?;
            if self.dom_range_is_attr_rooted(this)? {
                let stored = self.dom_range_attr_node(this)?;
                if !self.dom_range_same_attr(stored, node)? {
                    return Err(self.dom_exception(
                        "WrongDocumentError",
                        "The Attr node does not share the range's root",
                    ));
                }
                if offset != 0 {
                    return Err(self.dom_exception(
                        "IndexSizeError",
                        "The offset is larger than the Attr node's length",
                    ));
                }
                return Ok(Val::number(0.0));
            }
            return Err(self.dom_exception(
                "WrongDocumentError",
                "The Attr node does not share the range's root",
            ));
        }
        let node = self.dom_node_argument(node)?;
        let offset = self.dom_unsigned_long(offset)?;
        let result = self.dom_host_call(|host| host.range_compare_point(range, node, offset))?;
        Ok(Val::number(f64::from(result)))
    }

    /// `Range.compareBoundaryPoints(how, sourceRange)` (WHATWG DOM §5.6).
    ///
    /// Spec step 1: an unknown `how` is `NotSupportedError`. Step 2: a
    /// `sourceRange` whose boundary points are in another tree is
    /// `WrongDocumentError`; the host reports both. Two ranges rooted at the
    /// same `Attr` node compare equal; any other `Attr` involvement crosses
    /// roots and is a `WrongDocumentError`.
    pub(crate) fn dom_range_compare_boundary_points(
        &mut self,
        this: Val<'gc>,
        how: Val<'gc>,
        source: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let range = self.dom_range_id(this)?;
        let how = self.dom_unsigned_short(how)?;
        if !COMPARE_HOWS.iter().any(|(code, _)| *code == how) {
            return Err(self.dom_exception(
                "NotSupportedError",
                "The comparison method provided is not supported",
            ));
        }
        let this_attr = self.dom_range_is_attr_rooted(this)?;
        let source_attr = self.dom_range_is_attr_rooted_by_val(source)?;
        if this_attr || source_attr {
            if this_attr && source_attr {
                let first = self.dom_range_attr_node(this)?;
                let second = self.dom_range_attr_node(source)?;
                if self.dom_range_same_attr(first, second)? {
                    return Ok(Val::number(0.0));
                }
            }
            return Err(self.dom_exception(
                "WrongDocumentError",
                "The ranges do not share a common root",
            ));
        }
        let source = self.dom_range_argument(source)?;
        let result =
            self.dom_host_call(|host| host.range_compare_boundary_points(range, how, source))?;
        Ok(Val::number(f64::from(result)))
    }

    /// Whether the `Range` wrapper in `value` is `Attr`-rooted. A non-`Range`
    /// value answers `false` so callers keep the Web IDL brand check in
    /// [`Self::dom_range_argument`].
    fn dom_range_is_attr_rooted_by_val(&mut self, value: Val<'gc>) -> Result<bool, Fail<'gc>> {
        let Some(cell) = value.cell else {
            return Ok(false);
        };
        if self.kind(cell)? != KIND_DOM_RANGE {
            return Ok(false);
        }
        self.dom_range_is_attr_rooted(value)
    }

    /// An empty `DocumentFragment` in the primary document: the §5.6
    /// `cloneContents`/`extractContents` answer for an `Attr`-rooted range,
    /// whose length-0 span contains no nodes.
    fn dom_range_empty_fragment(&mut self) -> Result<Val<'gc>, Fail<'gc>> {
        let document = self.dom_host_call(|host| Ok(host.handle_of_document()))?;
        let fragment = self.dom_host_call(|host| host.create_document_fragment_in(document))?;
        self.dom_wrap(fragment)
    }

    /// `Range.cloneContents()` (WHATWG DOM §5.6). An `Attr`-rooted range
    /// clones to an empty fragment.
    pub(crate) fn dom_range_clone_contents(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if self.dom_range_is_attr_rooted(this)? {
            return self.dom_range_empty_fragment();
        }
        let range = self.dom_range_id(this)?;
        let fragment = self.dom_host_call(|host| host.range_clone_contents(range))?;
        self.dom_wrap(fragment)
    }

    /// `Range.deleteContents()` (WHATWG DOM §5.6). An `Attr`-rooted range is
    /// already empty, so this is a no-op.
    pub(crate) fn dom_range_delete_contents(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if self.dom_range_is_attr_rooted(this)? {
            return Ok(Val::undef());
        }
        let range = self.dom_range_id(this)?;
        self.dom_host_call(|host| host.range_delete_contents(range))?;
        Ok(Val::undef())
    }

    /// `Range.extractContents()` (WHATWG DOM §5.6). An `Attr`-rooted range
    /// extracts to an empty fragment.
    pub(crate) fn dom_range_extract_contents(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if self.dom_range_is_attr_rooted(this)? {
            return self.dom_range_empty_fragment();
        }
        let range = self.dom_range_id(this)?;
        let fragment = self.dom_host_call(|host| host.range_extract_contents(range))?;
        self.dom_wrap(fragment)
    }

    /// `Range.createContextualFragment(string)` (DOM Parsing & Serialization §6 /
    /// WHATWG HTML §13.5). Parses `string` in the context of this range's start
    /// node (falling back to HTML `body` for an `Attr`-rooted range).
    pub(crate) fn dom_range_create_contextual_fragment(
        &mut self,
        this: Val<'gc>,
        fragment_arg: Option<Val<'gc>>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let range = self.dom_range_id(this)?;
        let Some(raw) = fragment_arg else {
            return Err(self.type_error(
                "Failed to execute 'createContextualFragment' on 'Range': 1 argument required, but only 0 present.",
            ));
        };
        let html = self.to_string(raw)?;
        let host_range = if self.dom_range_is_attr_rooted(this)? {
            0
        } else {
            range
        };
        let fragment =
            self.dom_host_call(|host| host.range_create_contextual_fragment(host_range, &html))?;
        self.dom_wrap(fragment)
    }

    /// `Range.insertNode(node)` (WHATWG DOM §5.6). Neither the inserted node
    /// nor the range's start node may be an `Attr`: both are
    /// `HierarchyRequestError`.
    pub(crate) fn dom_range_insert_node(
        &mut self,
        this: Val<'gc>,
        node: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let range = self.dom_range_id(this)?;
        if self.dom_range_attr_cell(node)?.is_some() || self.dom_range_is_attr_rooted(this)? {
            return Err(self.dom_exception(
                "HierarchyRequestError",
                "An Attr node cannot be inserted into a range",
            ));
        }
        let node = self.dom_node_argument(node)?;
        let start = self.dom_host_call(|host| host.range_start_container(range))?;
        let node = if self.dom_document_of(node)? == self.dom_document_of(start)? {
            node
        } else {
            // Spec: WHATWG DOM §5.6, insert node into range: the validity
            // steps run before pre-insert's adopt, so a failing insert leaves
            // the node in its original document; a passing one adopts it into
            // the range's document and inserts there.
            self.dom_host_call(|host| host.range_insert_node_pre_check(range, node))?;
            self.dom_adopt_into_parent(start, node)?
        };
        self.dom_host_call(|host| host.range_insert_node(range, node))?;
        Ok(Val::undef())
    }

    /// `Range.surroundContents(newParent)` (WHATWG DOM §5.6). An `Attr`
    /// argument or an `Attr`-rooted range is a `HierarchyRequestError`.
    pub(crate) fn dom_range_surround_contents(
        &mut self,
        this: Val<'gc>,
        new_parent: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let range = self.dom_range_id(this)?;
        if self.dom_range_attr_cell(new_parent)?.is_some() || self.dom_range_is_attr_rooted(this)? {
            return Err(self.dom_exception(
                "HierarchyRequestError",
                "An Attr node is not a valid surround parent",
            ));
        }
        let new_parent = self.dom_node_argument(new_parent)?;
        let start = self.dom_host_call(|host| host.range_start_container(range))?;
        if self.dom_document_of(new_parent)? == self.dom_document_of(start)? {
            self.dom_host_call(|host| host.range_surround_contents(range, new_parent))?;
            return Ok(Val::undef());
        }
        // Spec: WHATWG DOM §5.6, `surroundContents`, composed from the host's
        // own primitives because `new_parent` lives in another document: the
        // checks (steps 1–2) run before anything is extracted, `new_parent` is
        // emptied while still in its own document (step 4), and only then
        // adopted for the insert (pre-insert's adopt, step 5).
        self.dom_host_call(|host| host.range_surround_contents_pre_check(range, new_parent))?;
        let fragment = self.dom_host_call(|host| host.range_extract_contents(range))?;
        while let Some(child) = self.dom_host_call(|host| host.first_child(new_parent))? {
            self.dom_host_call(|host| host.remove_child(new_parent, child))?;
        }
        // Step 5 is `insertNode(newParent)`, whose validity steps run before
        // pre-insert's adopt: a failing insert leaves the emptied `newParent`
        // in its own document.
        self.dom_host_call(|host| host.range_insert_node_pre_check(range, new_parent))?;
        let new_parent = self.dom_adopt_into_parent(start, new_parent)?;
        self.dom_host_call(|host| host.range_insert_node(range, new_parent))?;
        self.dom_host_call(|host| host.append_child(new_parent, fragment))?;
        self.dom_host_call(|host| host.range_select_node(range, new_parent))?;
        Ok(Val::undef())
    }

    /// `Range.toString()` (WHATWG DOM §5.6 stringifier). An `Attr`-rooted
    /// range stringifies to the empty string.
    pub(crate) fn dom_range_to_string(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        if self.dom_range_is_attr_rooted(this)? {
            return self.new_string("");
        }
        let range = self.dom_range_id(this)?;
        let text = self.dom_host_call(|host| host.range_to_string(range))?;
        self.new_string(&text)
    }

    /// `Range.isPointInRange(node, offset)` (WHATWG DOM §5.6). An `Attr`
    /// point never lies in a document-rooted range; inside the same
    /// `Attr`-rooted range only offset 0 qualifies.
    pub(crate) fn dom_range_is_point_in_range(
        &mut self,
        this: Val<'gc>,
        node: Val<'gc>,
        offset: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let range = self.dom_range_id(this)?;
        if self.dom_range_attr_cell(node)?.is_some() {
            let offset = self.dom_unsigned_long(offset)?;
            if self.dom_range_is_attr_rooted(this)? {
                let stored = self.dom_range_attr_node(this)?;
                if self.dom_range_same_attr(stored, node)? {
                    if offset != 0 {
                        return Err(self.dom_exception(
                            "IndexSizeError",
                            "The offset is larger than the Attr node's length",
                        ));
                    }
                    return Ok(Val::bool(true));
                }
            }
            return Ok(Val::bool(false));
        }
        let node = self.dom_node_argument(node)?;
        let offset = self.dom_unsigned_long(offset)?;
        let inside =
            self.dom_host_call(|host| host.range_is_point_in_range(range, node, offset))?;
        Ok(Val::bool(inside))
    }

    /// `Range.intersectsNode(node)` (WHATWG DOM §5.6). An `Attr` node only
    /// intersects the range rooted at itself.
    pub(crate) fn dom_range_intersects_node(
        &mut self,
        this: Val<'gc>,
        node: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let range = self.dom_range_id(this)?;
        if self.dom_range_attr_cell(node)?.is_some() {
            if self.dom_range_is_attr_rooted(this)? {
                let stored = self.dom_range_attr_node(this)?;
                return Ok(Val::bool(self.dom_range_same_attr(stored, node)?));
            }
            return Ok(Val::bool(false));
        }
        let node = self.dom_node_argument(node)?;
        let intersects = self.dom_host_call(|host| host.range_intersects_node(range, node))?;
        Ok(Val::bool(intersects))
    }

    /// `Range.cloneRange()` (WHATWG DOM §5.6). An `Attr`-rooted range clones
    /// to a second range rooted at the same `Attr` node.
    pub(crate) fn dom_range_clone_range(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let range = self.dom_range_id(this)?;
        let clone = self.dom_host_call(|host| host.range_clone(range))?;
        let wrapper = self.dom_wrap_range(clone)?;
        if self.dom_range_is_attr_rooted(this)? {
            let stored = self.dom_range_attr_node(this)?;
            self.dom_range_root_at_attr(wrapper, stored)?;
        }
        Ok(wrapper)
    }

    /// `Range.detach()` (WHATWG DOM §5.6): a no-op that keeps the range live.
    pub(crate) fn dom_range_detach(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let range = self.dom_range_id(this)?;
        self.dom_host_call(|host| host.range_detach(range))?;
        Ok(Val::undef())
    }

    /// A `Range` argument, with the Web IDL typed-argument message.
    fn dom_range_argument(&mut self, value: Val<'gc>) -> Result<u64, Fail<'gc>> {
        let Some(cell) = value.cell else {
            return Err(self.type_error("parameter 2 is not of type 'Range'"));
        };
        if self.kind(cell)? != KIND_DOM_RANGE {
            return Err(self.type_error("parameter 2 is not of type 'Range'"));
        }
        let text = self.scope.get(cell).map_err(fail_gc)?.text().to_owned();
        text.parse::<u64>()
            .map_err(|_| host("Range wrapper holds a corrupt handle"))
    }

    /// Web IDL `unsigned short` conversion (WHATWG Web IDL §3.2.7).
    fn dom_unsigned_short(&mut self, value: Val<'gc>) -> Result<u16, Fail<'gc>> {
        let number = self.to_number(value)?;
        if !number.is_finite() {
            return Ok(0);
        }
        let modulo = number.trunc() % 65_536.0;
        let positive = if modulo < 0.0 {
            modulo + 65_536.0
        } else {
            modulo
        };
        // `positive` is an integer in `[0, 2^16)`, so the cast cannot saturate.
        Ok(positive as u16)
    }

    /// `new StaticRange(init)` (WHATWG DOM §5.5 and §5.7).
    ///
    /// Web IDL §3.2.1: every `StaticRangeInit` member is required, so a missing
    /// member or a non-`Node` container is `TypeError`. §5.7 then rejects a
    /// `DocumentType` container with `InvalidNodeTypeError`; the offsets are
    /// **not** validated, and an inverted pair is kept as written, because a
    /// `StaticRange` is a snapshot and not a live range.
    ///
    /// A positional `(startContainer, startOffset, endContainer, endOffset)`
    /// call is accepted too: a `Node` first argument cannot be a
    /// `StaticRangeInit` dictionary, so the two forms never collide.
    pub(crate) fn dom_static_range_constructor(
        &mut self,
        args: &[Val<'gc>],
        new_target: Val<'gc>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !construct {
            return Err(self.type_error("Constructor StaticRange requires 'new'"));
        }
        let positional = match args.first() {
            Some(value) => self.is_node_value(*value)?,
            None => false,
        };
        let values = if positional {
            self.dom_static_range_positional(args)?
        } else {
            self.dom_static_range_dictionary(args.first().copied())?
        };
        let proto = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_STATIC_RANGE_PROTO_ROOT)
            .map_err(fail_gc)?;
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_DOM_STATIC_RANGE);
            cell.set_proto(token.field(proto));
            cell.extra_mut().set_keys(vec![
                values[0].to_string(),
                values[1].to_string(),
                values[2].to_string(),
                values[3].to_string(),
            ]);
            cell
        })?;
        crate::native::apply_new_target(self, Val::from_cell(cell), new_target)
    }

    /// Whether `value` is a DOM node wrapper (the `StaticRange` call-form probe).
    fn is_node_value(&mut self, value: Val<'gc>) -> Result<bool, Fail<'gc>> {
        let Some(cell) = value.cell else {
            return Ok(false);
        };
        Ok(self.kind(cell)? == crate::cell::KIND_DOM_NODE)
    }

    /// The positional `StaticRange` call form.
    fn dom_static_range_positional(&mut self, args: &[Val<'gc>]) -> Result<[u64; 4], Fail<'gc>> {
        let mut values = [0_u64; 4];
        for (index, (name, slot)) in [
            (STATIC_RANGE_START_CONTAINER, 0_usize),
            (STATIC_RANGE_START_OFFSET, 1),
            (STATIC_RANGE_END_CONTAINER, 2),
            (STATIC_RANGE_END_OFFSET, 3),
        ]
        .into_iter()
        .enumerate()
        {
            let value = args.get(slot).copied().unwrap_or_else(Val::undef);
            values[index] = if index % 2 == 0 {
                self.dom_static_container(value, name)?
            } else {
                u64::from(self.dom_unsigned_long(value)?)
            };
        }
        Ok(values)
    }

    /// The `StaticRangeInit` dictionary call form.
    fn dom_static_range_dictionary(
        &mut self,
        init: Option<Val<'gc>>,
    ) -> Result<[u64; 4], Fail<'gc>> {
        let Some(init) = init.filter(|value| !self.is_undefined(*value) && !self.is_null(*value))
        else {
            return Err(self.type_error("StaticRangeInit is required"));
        };
        let start_container = self.get_str(init, STATIC_RANGE_START_CONTAINER)?;
        let start_offset = self.get_str(init, STATIC_RANGE_START_OFFSET)?;
        let end_container = self.get_str(init, STATIC_RANGE_END_CONTAINER)?;
        let end_offset = self.get_str(init, STATIC_RANGE_END_OFFSET)?;
        if self.is_undefined(start_container)
            || self.is_undefined(start_offset)
            || self.is_undefined(end_container)
            || self.is_undefined(end_offset)
        {
            return Err(self.type_error("StaticRangeInit is missing a required member"));
        }
        Ok([
            self.dom_static_container(start_container, STATIC_RANGE_START_CONTAINER)?,
            u64::from(self.dom_unsigned_long(start_offset)?),
            self.dom_static_container(end_container, STATIC_RANGE_END_CONTAINER)?,
            u64::from(self.dom_unsigned_long(end_offset)?),
        ])
    }

    /// Validates a `StaticRange` boundary container.
    ///
    /// Spec: WHATWG DOM §5.7: `startContainer` and `endContainer` are `Node`,
    /// and a `DocumentType` is `InvalidNodeTypeError`. The VM can answer the
    /// node-kind check from `nodeType`, so no extra host entry is needed.
    fn dom_static_container(&mut self, value: Val<'gc>, name: &str) -> Result<u64, Fail<'gc>> {
        if self.is_null(value) || self.is_undefined(value) {
            return Err(self.type_error(&format!(
                "Failed to construct 'StaticRange': Failed to read the '{name}' property from 'StaticRangeInit': The provided value is not of type 'Node'."
            )));
        }
        // Spec: WHATWG DOM §5.7: an `Attr` node is rejected with
        // `InvalidNodeTypeError`, just like `DocumentType`.
        if self.dom_range_attr_cell(value)?.is_some() {
            return Err(self.dom_exception(
                "InvalidNodeTypeError",
                &format!("The {name} provided is an Attr"),
            ));
        }
        let handle = self.dom_node_argument(value)?;
        if self.dom_host_call(|host| host.node_type(handle))? == NODE_TYPE_DOCUMENT_TYPE {
            return Err(self.dom_exception(
                "InvalidNodeTypeError",
                &format!("The {name} provided is a DocumentType"),
            ));
        }
        Ok(handle)
    }

    /// `StaticRange.startContainer` (WHATWG DOM §5.7).
    pub(crate) fn dom_static_range_start_container(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_static_range_field(this, 0)?;
        self.dom_wrap(handle)
    }

    /// `StaticRange.startOffset` (WHATWG DOM §5.7).
    pub(crate) fn dom_static_range_start_offset(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let offset = self.dom_static_range_field(this, 1)?;
        // Offsets were stored as `unsigned long`, so the value is below 2^32.
        Ok(Val::number(offset as f64))
    }

    /// `StaticRange.endContainer` (WHATWG DOM §5.7).
    pub(crate) fn dom_static_range_end_container(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_static_range_field(this, 2)?;
        self.dom_wrap(handle)
    }

    /// `StaticRange.endOffset` (WHATWG DOM §5.7).
    pub(crate) fn dom_static_range_end_offset(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let offset = self.dom_static_range_field(this, 3)?;
        // Offsets were stored as `unsigned long`, so the value is below 2^32.
        Ok(Val::number(offset as f64))
    }

    /// `StaticRange.collapsed` (WHATWG DOM §5.3): both stored points coincide.
    pub(crate) fn dom_static_range_collapsed(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let start_container = self.dom_static_range_field(this, 0)?;
        let start_offset = self.dom_static_range_field(this, 1)?;
        let end_container = self.dom_static_range_field(this, 2)?;
        let end_offset = self.dom_static_range_field(this, 3)?;
        Ok(Val::bool(
            start_container == end_container && start_offset == end_offset,
        ))
    }

    /// Reads one stored `StaticRange` field with the Web IDL brand check.
    fn dom_static_range_field(&mut self, this: Val<'gc>, index: usize) -> Result<u64, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.kind(cell)? != KIND_DOM_STATIC_RANGE {
            return Err(self.type_error("Illegal invocation"));
        }
        let text = self
            .scope
            .get(cell)
            .map_err(fail_gc)?
            .keys_slice()
            .get(index)
            .cloned()
            .ok_or_else(|| host("StaticRange wrapper is missing a field"))?;
        text.parse::<u64>()
            .map_err(|_| host("StaticRange wrapper holds a corrupt field"))
    }
}

/// Hidden own-property keys for an `Attr`-rooted live range (WHATWG DOM §5.6,
/// `Range` boundary points over `Attr` nodes, whatwg/dom#607). An `Attr`
/// node's length is 0, its root is itself, and it has no parent, so a range
/// rooted at one never consults the host registry while the flag is set.
const RANGE_ATTR_ROOT: &str = "\0attrRoot";
const RANGE_ATTR_NODE: &str = "\0attrNode";

impl<'gc> Interp<'gc> {
    /// The `Attr` wrapper cell when `value` is one, else `None`.
    ///
    /// Spec: WHATWG DOM §4.9. `Attr` wrappers deliberately do not inherit
    /// `Node.prototype`, so they are not `KIND_DOM_NODE` cells and never reach
    /// [`Interp::dom_node_argument`].
    fn dom_range_attr_cell(
        &mut self,
        value: Val<'gc>,
    ) -> Result<Option<Gc<'gc, JsCell>>, Fail<'gc>> {
        let Some(cell) = value.cell else {
            return Ok(None);
        };
        if self.kind(cell)? == KIND_DOM_ATTR {
            return Ok(Some(cell));
        }
        Ok(None)
    }

    /// Whether `this` range is currently rooted at an `Attr` node.
    fn dom_range_is_attr_rooted(&mut self, this: Val<'gc>) -> Result<bool, Fail<'gc>> {
        let cell = self.dom_range_id_cell(this)?;
        let value = self.get_str(Val::from_cell(cell), RANGE_ATTR_ROOT)?;
        if self.is_undefined(value) {
            return Ok(false);
        }
        self.to_boolean(value)
    }

    /// The stored `Attr` node of an `Attr`-rooted range.
    fn dom_range_attr_node(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.dom_range_id_cell(this)?;
        let value = self.get_str(Val::from_cell(cell), RANGE_ATTR_NODE)?;
        if value.cell.is_none() {
            return Err(host("Attr-rooted range lost its Attr node"));
        }
        Ok(value)
    }

    /// The `Range` wrapper cell with the Web IDL brand check.
    fn dom_range_id_cell(&mut self, this: Val<'gc>) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.kind(cell)? != KIND_DOM_RANGE {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(cell)
    }

    /// Roots `this` range at `attr`: both boundaries become `(attr, 0)`.
    ///
    /// Spec: WHATWG DOM §5.6 `setStart`/`setEnd` with an `Attr` node at offset
    /// 0, and `selectNodeContents` over an `Attr` node.
    fn dom_range_root_at_attr(&mut self, this: Val<'gc>, attr: Val<'gc>) -> Result<(), Fail<'gc>> {
        let cell = self.dom_range_id_cell(this)?;
        self.def_val(
            cell,
            &PKey::Str(RANGE_ATTR_ROOT.into()),
            Val::bool(true),
            true,
            false,
            true,
        )?;
        self.def_val(
            cell,
            &PKey::Str(RANGE_ATTR_NODE.into()),
            attr,
            true,
            false,
            true,
        )
    }

    /// Leaves an `Attr` root behind: the next boundary write consults the host
    /// registry again.
    fn dom_range_unroot_attr(&mut self, this: Val<'gc>) -> Result<(), Fail<'gc>> {
        let cell = self.dom_range_id_cell(this)?;
        self.def_val(
            cell,
            &PKey::Str(RANGE_ATTR_ROOT.into()),
            Val::bool(false),
            true,
            false,
            true,
        )
    }

    /// Whether two stored `Attr` values name the same attribute node.
    fn dom_range_same_attr(
        &mut self,
        first: Val<'gc>,
        second: Val<'gc>,
    ) -> Result<bool, Fail<'gc>> {
        self.same_value(first, second)
    }
}
