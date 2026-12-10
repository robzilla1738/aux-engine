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
use crate::cell::{JsCell, KIND_DOM_RANGE, KIND_DOM_STATIC_RANGE};
use crate::native::{DOM_RANGE_CACHE_ROOT, DOM_RANGE_PROTO_ROOT, DOM_STATIC_RANGE_PROTO_ROOT};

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
            cell.proto = token.field(proto);
            cell.text = handle.to_string();
            cell
        })?;
        let value = Val::from_cell(cell);
        self.def_val(cache, &PKey::Str(key), value, true, false, false)?;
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
        let text = self.scope.get(cell).map_err(fail_gc)?.text.clone();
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

    /// `Range.startContainer` (WHATWG DOM §5.3).
    pub(crate) fn dom_range_start_container(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let range = self.dom_range_id(this)?;
        let node = self.dom_host_call(|host| host.range_start_container(range))?;
        self.dom_wrap(node)
    }

    /// `Range.startOffset` (WHATWG DOM §5.3).
    pub(crate) fn dom_range_start_offset(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let range = self.dom_range_id(this)?;
        let offset = self.dom_host_call(|host| host.range_start_offset(range))?;
        Ok(Val::number(f64::from(offset)))
    }

    /// `Range.endContainer` (WHATWG DOM §5.3).
    pub(crate) fn dom_range_end_container(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let range = self.dom_range_id(this)?;
        let node = self.dom_host_call(|host| host.range_end_container(range))?;
        self.dom_wrap(node)
    }

    /// `Range.endOffset` (WHATWG DOM §5.3).
    pub(crate) fn dom_range_end_offset(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let range = self.dom_range_id(this)?;
        let offset = self.dom_host_call(|host| host.range_end_offset(range))?;
        Ok(Val::number(f64::from(offset)))
    }

    /// `Range.collapsed` (WHATWG DOM §5.3).
    pub(crate) fn dom_range_collapsed(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let range = self.dom_range_id(this)?;
        let collapsed = self.dom_host_call(|host| host.range_collapsed(range))?;
        Ok(Val::bool(collapsed))
    }

    /// `Range.commonAncestorContainer` (WHATWG DOM §5.6).
    pub(crate) fn dom_range_common_ancestor(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let range = self.dom_range_id(this)?;
        let node = self.dom_host_call(|host| host.range_common_ancestor(range))?;
        self.dom_wrap(node)
    }

    /// `Range.setStart(node, offset)` (WHATWG DOM §5.6).
    pub(crate) fn dom_range_set_start(
        &mut self,
        this: Val<'gc>,
        node: Val<'gc>,
        offset: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let range = self.dom_range_id(this)?;
        let node = self.dom_node_argument(node)?;
        let offset = self.dom_unsigned_long(offset)?;
        self.dom_host_call(|host| host.range_set_start(range, node, offset))?;
        Ok(Val::undef())
    }

    /// `Range.setEnd(node, offset)` (WHATWG DOM §5.6).
    pub(crate) fn dom_range_set_end(
        &mut self,
        this: Val<'gc>,
        node: Val<'gc>,
        offset: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let range = self.dom_range_id(this)?;
        let node = self.dom_node_argument(node)?;
        let offset = self.dom_unsigned_long(offset)?;
        self.dom_host_call(|host| host.range_set_end(range, node, offset))?;
        Ok(Val::undef())
    }

    /// `Range.setStartBefore(node)` (WHATWG DOM §5.6).
    pub(crate) fn dom_range_set_start_before(
        &mut self,
        this: Val<'gc>,
        node: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let range = self.dom_range_id(this)?;
        let node = self.dom_node_argument(node)?;
        self.dom_host_call(|host| host.range_set_start_before(range, node))?;
        Ok(Val::undef())
    }

    /// `Range.setStartAfter(node)` (WHATWG DOM §5.6).
    pub(crate) fn dom_range_set_start_after(
        &mut self,
        this: Val<'gc>,
        node: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let range = self.dom_range_id(this)?;
        let node = self.dom_node_argument(node)?;
        self.dom_host_call(|host| host.range_set_start_after(range, node))?;
        Ok(Val::undef())
    }

    /// `Range.setEndBefore(node)` (WHATWG DOM §5.6).
    pub(crate) fn dom_range_set_end_before(
        &mut self,
        this: Val<'gc>,
        node: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let range = self.dom_range_id(this)?;
        let node = self.dom_node_argument(node)?;
        self.dom_host_call(|host| host.range_set_end_before(range, node))?;
        Ok(Val::undef())
    }

    /// `Range.setEndAfter(node)` (WHATWG DOM §5.6).
    pub(crate) fn dom_range_set_end_after(
        &mut self,
        this: Val<'gc>,
        node: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let range = self.dom_range_id(this)?;
        let node = self.dom_node_argument(node)?;
        self.dom_host_call(|host| host.range_set_end_after(range, node))?;
        Ok(Val::undef())
    }

    /// `Range.collapse(toStart = false)` (WHATWG DOM §5.6).
    pub(crate) fn dom_range_collapse(
        &mut self,
        this: Val<'gc>,
        to_start: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let range = self.dom_range_id(this)?;
        let to_start = self.to_boolean(to_start)?;
        self.dom_host_call(|host| host.range_collapse(range, to_start))?;
        Ok(Val::undef())
    }

    /// `Range.selectNode(node)` (WHATWG DOM §5.6).
    pub(crate) fn dom_range_select_node(
        &mut self,
        this: Val<'gc>,
        node: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let range = self.dom_range_id(this)?;
        let node = self.dom_node_argument(node)?;
        self.dom_host_call(|host| host.range_select_node(range, node))?;
        Ok(Val::undef())
    }

    /// `Range.selectNodeContents(node)` (WHATWG DOM §5.6).
    pub(crate) fn dom_range_select_node_contents(
        &mut self,
        this: Val<'gc>,
        node: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let range = self.dom_range_id(this)?;
        let node = self.dom_node_argument(node)?;
        self.dom_host_call(|host| host.range_select_node_contents(range, node))?;
        Ok(Val::undef())
    }

    /// `Range.comparePoint(node, offset)` (WHATWG DOM §5.6): -1, 0, or 1.
    pub(crate) fn dom_range_compare_point(
        &mut self,
        this: Val<'gc>,
        node: Val<'gc>,
        offset: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let range = self.dom_range_id(this)?;
        let node = self.dom_node_argument(node)?;
        let offset = self.dom_unsigned_long(offset)?;
        let result = self.dom_host_call(|host| host.range_compare_point(range, node, offset))?;
        Ok(Val::number(f64::from(result)))
    }

    /// `Range.compareBoundaryPoints(how, sourceRange)` (WHATWG DOM §5.6).
    ///
    /// Spec step 1: an unknown `how` is `NotSupportedError`. Step 2: a
    /// `sourceRange` whose boundary points are in another tree is
    /// `WrongDocumentError`; the host reports both.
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
        let source = self.dom_range_argument(source)?;
        let result =
            self.dom_host_call(|host| host.range_compare_boundary_points(range, how, source))?;
        Ok(Val::number(f64::from(result)))
    }

    /// `Range.cloneContents()` (WHATWG DOM §5.6).
    pub(crate) fn dom_range_clone_contents(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let range = self.dom_range_id(this)?;
        let fragment = self.dom_host_call(|host| host.range_clone_contents(range))?;
        self.dom_wrap(fragment)
    }

    /// `Range.deleteContents()` (WHATWG DOM §5.6).
    pub(crate) fn dom_range_delete_contents(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let range = self.dom_range_id(this)?;
        self.dom_host_call(|host| host.range_delete_contents(range))?;
        Ok(Val::undef())
    }

    /// `Range.extractContents()` (WHATWG DOM §5.6).
    pub(crate) fn dom_range_extract_contents(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let range = self.dom_range_id(this)?;
        let fragment = self.dom_host_call(|host| host.range_extract_contents(range))?;
        self.dom_wrap(fragment)
    }

    /// `Range.insertNode(node)` (WHATWG DOM §5.6).
    pub(crate) fn dom_range_insert_node(
        &mut self,
        this: Val<'gc>,
        node: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let range = self.dom_range_id(this)?;
        let node = self.dom_node_argument(node)?;
        self.dom_host_call(|host| host.range_insert_node(range, node))?;
        Ok(Val::undef())
    }

    /// `Range.surroundContents(newParent)` (WHATWG DOM §5.6).
    pub(crate) fn dom_range_surround_contents(
        &mut self,
        this: Val<'gc>,
        new_parent: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let range = self.dom_range_id(this)?;
        let new_parent = self.dom_node_argument(new_parent)?;
        self.dom_host_call(|host| host.range_surround_contents(range, new_parent))?;
        Ok(Val::undef())
    }

    /// `Range.toString()` (WHATWG DOM §5.6 stringifier).
    pub(crate) fn dom_range_to_string(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let range = self.dom_range_id(this)?;
        let text = self.dom_host_call(|host| host.range_to_string(range))?;
        self.new_string(&text)
    }

    /// `Range.isPointInRange(node, offset)` (WHATWG DOM §5.6).
    pub(crate) fn dom_range_is_point_in_range(
        &mut self,
        this: Val<'gc>,
        node: Val<'gc>,
        offset: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let range = self.dom_range_id(this)?;
        let node = self.dom_node_argument(node)?;
        let offset = self.dom_unsigned_long(offset)?;
        let inside =
            self.dom_host_call(|host| host.range_is_point_in_range(range, node, offset))?;
        Ok(Val::bool(inside))
    }

    /// `Range.intersectsNode(node)` (WHATWG DOM §5.6).
    pub(crate) fn dom_range_intersects_node(
        &mut self,
        this: Val<'gc>,
        node: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let range = self.dom_range_id(this)?;
        let node = self.dom_node_argument(node)?;
        let intersects = self.dom_host_call(|host| host.range_intersects_node(range, node))?;
        Ok(Val::bool(intersects))
    }

    /// `Range.cloneRange()` (WHATWG DOM §5.6).
    pub(crate) fn dom_range_clone_range(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let range = self.dom_range_id(this)?;
        let clone = self.dom_host_call(|host| host.range_clone(range))?;
        self.dom_wrap_range(clone)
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
        let text = self.scope.get(cell).map_err(fail_gc)?.text.clone();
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
            cell.proto = token.field(proto);
            cell.keys = vec![
                values[0].to_string(),
                values[1].to_string(),
                values[2].to_string(),
                values[3].to_string(),
            ];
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
            .keys
            .get(index)
            .cloned()
            .ok_or_else(|| host("StaticRange wrapper is missing a field"))?;
        text.parse::<u64>()
            .map_err(|_| host("StaticRange wrapper holds a corrupt field"))
    }
}
