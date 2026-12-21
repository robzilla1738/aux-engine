//! `DOMRectReadOnly`, `DOMRect`, `ResizeObserver`, and `IntersectionObserver`.
//!
//! Spec: Geometry Interfaces Level 1 §3 (`DOMRectReadOnly` and `DOMRect`),
//! Resize Observer Level 1 §§2–3 (`ResizeObserver`, `ResizeObserverEntry`,
//! `ResizeObserverSize`), and Intersection Observer §§2–3
//! (`IntersectionObserver`, `IntersectionObserverEntry`).

use ae_gc::{Gc, GcError, GcScope};

use super::exec_run::fail_gc;
use super::{CallMode, Fail, Interp, Microtask, PKey, Val, host};
use crate::ClientRect;
use crate::cell::{JsCell, KIND_ARRAY, KIND_ORDINARY};
use crate::native::{
    DOM_CACHE_ROOT, DOM_LAST_ERROR_ROOT, SYM_TO_STRING_TAG, apply_new_target, def_accessor_pair,
    def_gc, def_gc_key, make_fn,
};

pub(crate) const N_DOM_RECT_RO_CTOR: u32 = 3550;
pub(crate) const N_DOM_RECT_RO_FROM_RECT: u32 = 3551;
pub(crate) const N_DOM_RECT_CTOR: u32 = 3552;
pub(crate) const N_DOM_RECT_FROM_RECT: u32 = 3553;
pub(crate) const N_DOM_RECT_X: u32 = 3554;
pub(crate) const N_DOM_RECT_Y: u32 = 3555;
pub(crate) const N_DOM_RECT_W: u32 = 3556;
pub(crate) const N_DOM_RECT_H: u32 = 3557;
pub(crate) const N_DOM_RECT_TOP: u32 = 3558;
pub(crate) const N_DOM_RECT_RIGHT: u32 = 3559;
pub(crate) const N_DOM_RECT_BOTTOM: u32 = 3560;
pub(crate) const N_DOM_RECT_LEFT: u32 = 3561;
pub(crate) const N_DOM_RECT_TO_JSON: u32 = 3562;
pub(crate) const N_DOM_RECT_SET_X: u32 = 3563;
pub(crate) const N_DOM_RECT_SET_Y: u32 = 3564;
pub(crate) const N_DOM_RECT_SET_W: u32 = 3565;
pub(crate) const N_DOM_RECT_SET_H: u32 = 3566;

pub(crate) const N_RESIZE_OBSERVER_CTOR: u32 = 3568;
pub(crate) const N_RESIZE_OBSERVER_OBSERVE: u32 = 3569;
pub(crate) const N_RESIZE_OBSERVER_UNOBSERVE: u32 = 3570;
pub(crate) const N_RESIZE_OBSERVER_DISCONNECT: u32 = 3571;
pub(crate) const N_RESIZE_OBSERVER_ENTRY_CTOR: u32 = 3572;
pub(crate) const N_RESIZE_OBSERVER_SIZE_CTOR: u32 = 3573;

pub(crate) const N_INTERSECTION_OBSERVER_CTOR: u32 = 3574;
pub(crate) const N_INTERSECTION_OBSERVER_OBSERVE: u32 = 3575;
pub(crate) const N_INTERSECTION_OBSERVER_UNOBSERVE: u32 = 3576;
pub(crate) const N_INTERSECTION_OBSERVER_DISCONNECT: u32 = 3577;
pub(crate) const N_INTERSECTION_OBSERVER_TAKE_RECORDS: u32 = 3578;
pub(crate) const N_INTERSECTION_OBSERVER_ROOT: u32 = 3579;
pub(crate) const N_INTERSECTION_OBSERVER_ROOT_MARGIN: u32 = 3580;
pub(crate) const N_INTERSECTION_OBSERVER_THRESHOLDS: u32 = 3581;
pub(crate) const N_INTERSECTION_OBSERVER_ENTRY_CTOR: u32 = 3582;

const BRAND_RECT_RO: u32 = 0x5245_4352;
const BRAND_RECT_MUT: u32 = 0x5245_434D;
const BRAND_RESIZE_OBSERVER: u32 = 0x5253_5A4F;
const BRAND_INTERSECTION_OBSERVER: u32 = 0x4958_4E4F;

const KEY_RECT_RO_PROTO: &str = "\0domRectRoProto";
const KEY_RECT_PROTO: &str = "\0domRectProto";
const KEY_RESIZE_OBS_PROTO: &str = "\0resizeObserverProto";
const KEY_RESIZE_ENTRY_PROTO: &str = "\0resizeObserverEntryProto";
const KEY_RESIZE_SIZE_PROTO: &str = "\0resizeObserverSizeProto";
const KEY_INTERSECT_OBS_PROTO: &str = "\0intersectionObserverProto";
const KEY_INTERSECT_ENTRY_PROTO: &str = "\0intersectionObserverEntryProto";
const KEY_RESIZE_LIST: &str = "\0resizeObservers";
const KEY_INTERSECT_LIST: &str = "\0intersectionObservers";
const KEY_OBSERVER_SCHEDULED: &str = "\0layoutObserversScheduled";
const KEY_OBSERVER_DELIVERING: &str = "\0layoutObserversDelivering";

/// Whether `id` belongs to `observers`.
pub(crate) fn owns(id: u32) -> bool {
    (N_DOM_RECT_RO_CTOR..=N_INTERSECTION_OBSERVER_ENTRY_CTOR).contains(&id)
}

/// Dispatches `observers` natives.
pub(crate) fn call<'gc>(
    vm: &mut Interp<'gc>,
    id: u32,
    this: Val<'gc>,
    args: &[Val<'gc>],
    new_target: Val<'gc>,
    construct: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    let arg = |index: usize| args.get(index).copied().unwrap_or_else(Val::undef);
    match id {
        N_DOM_RECT_RO_CTOR => vm.dom_rect_construct(args, new_target, construct, false),
        N_DOM_RECT_RO_FROM_RECT => vm.dom_rect_from_rect(arg(0), false),
        N_DOM_RECT_CTOR => vm.dom_rect_construct(args, new_target, construct, true),
        N_DOM_RECT_FROM_RECT => vm.dom_rect_from_rect(arg(0), true),
        N_DOM_RECT_X..=N_DOM_RECT_LEFT => vm.dom_rect_get(this, id),
        N_DOM_RECT_TO_JSON => vm.dom_rect_to_json(this),
        N_DOM_RECT_SET_X..=N_DOM_RECT_SET_H => vm.dom_rect_set(this, id, arg(0)),

        N_RESIZE_OBSERVER_CTOR => {
            vm.resize_observer_construct(arg(0), args.len(), new_target, construct)
        }
        N_RESIZE_OBSERVER_OBSERVE => vm.resize_observer_observe(this, arg(0), arg(1), args.len()),
        N_RESIZE_OBSERVER_UNOBSERVE => vm.resize_observer_unobserve(this, arg(0), args.len()),
        N_RESIZE_OBSERVER_DISCONNECT => vm.resize_observer_disconnect(this),
        N_RESIZE_OBSERVER_ENTRY_CTOR | N_RESIZE_OBSERVER_SIZE_CTOR => {
            Err(vm.type_error("Illegal constructor"))
        }

        N_INTERSECTION_OBSERVER_CTOR => {
            vm.intersection_observer_construct(arg(0), arg(1), args.len(), new_target, construct)
        }
        N_INTERSECTION_OBSERVER_OBSERVE => {
            vm.intersection_observer_observe(this, arg(0), args.len())
        }
        N_INTERSECTION_OBSERVER_UNOBSERVE => {
            vm.intersection_observer_unobserve(this, arg(0), args.len())
        }
        N_INTERSECTION_OBSERVER_DISCONNECT => vm.intersection_observer_disconnect(this),
        N_INTERSECTION_OBSERVER_TAKE_RECORDS => vm.intersection_observer_take_records(this),
        N_INTERSECTION_OBSERVER_ROOT => vm.intersection_observer_prop(this, "\0root"),
        N_INTERSECTION_OBSERVER_ROOT_MARGIN => vm.intersection_observer_prop(this, "\0rootMargin"),
        N_INTERSECTION_OBSERVER_THRESHOLDS => vm.intersection_observer_prop(this, "\0thresholds"),
        N_INTERSECTION_OBSERVER_ENTRY_CTOR => {
            vm.intersection_observer_entry_construct(arg(0), args.len(), new_target, construct)
        }
        _ => Err(host(format!("unknown observers native {id}"))),
    }
}

fn ordinary<'gc>(
    scope: &mut GcScope<'gc>,
    proto: Gc<'gc, JsCell>,
) -> Result<Gc<'gc, JsCell>, GcError> {
    scope.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_ORDINARY);
        cell.proto = token.field(proto);
        cell
    })
}

fn brand<'gc>(
    scope: &mut GcScope<'gc>,
    proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    name: &str,
) -> Result<(), GcError> {
    let tag = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(crate::cell::KIND_STRING);
        cell.extensible = false;
        name.clone_into(&mut cell.text);
        cell.proto = token.field(string_proto);
        cell
    })?;
    def_gc_key(
        scope,
        proto,
        crate::cell::Key::Sym(SYM_TO_STRING_TAG),
        tag,
        false,
        false,
        true,
    )
}

fn bind_ctor<'gc>(
    scope: &mut GcScope<'gc>,
    global: Gc<'gc, JsCell>,
    name: &str,
    length: u32,
    id: u32,
    proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
) -> Result<Gc<'gc, JsCell>, GcError> {
    let ctor = make_fn(scope, name, length, id, function_proto, true)?;
    def_gc(scope, ctor, "prototype", proto, false, false, false)?;
    def_gc(scope, proto, "constructor", ctor, true, false, true)?;
    def_gc(scope, global, name, ctor, true, false, true)?;
    Ok(ctor)
}

/// Installs `DOMRectReadOnly`, `DOMRect`, `ResizeObserver`, and
/// `IntersectionObserver` onto `global` and `cache`.
pub(crate) fn install<'gc>(
    scope: &mut GcScope<'gc>,
    global: Gc<'gc, JsCell>,
    cache: Gc<'gc, JsCell>,
    object_proto: Gc<'gc, JsCell>,
    array_proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
) -> Result<(), GcError> {
    // 1. DOMRectReadOnly & DOMRect (Geometry Interfaces 1 §3)
    let rect_ro_proto = ordinary(scope, object_proto)?;
    brand(scope, rect_ro_proto, string_proto, "DOMRectReadOnly")?;
    for (name, get_id) in [
        ("x", N_DOM_RECT_X),
        ("y", N_DOM_RECT_Y),
        ("width", N_DOM_RECT_W),
        ("height", N_DOM_RECT_H),
        ("top", N_DOM_RECT_TOP),
        ("right", N_DOM_RECT_RIGHT),
        ("bottom", N_DOM_RECT_BOTTOM),
        ("left", N_DOM_RECT_LEFT),
    ] {
        let getter = make_fn(
            scope,
            &format!("get {name}"),
            0,
            get_id,
            function_proto,
            false,
        )?;
        def_accessor_pair(scope, rect_ro_proto, name, Some(getter), None)?;
    }
    let to_json = make_fn(
        scope,
        "toJSON",
        0,
        N_DOM_RECT_TO_JSON,
        function_proto,
        false,
    )?;
    def_gc(scope, rect_ro_proto, "toJSON", to_json, true, true, true)?;
    let rect_ro_ctor = bind_ctor(
        scope,
        global,
        "DOMRectReadOnly",
        0,
        N_DOM_RECT_RO_CTOR,
        rect_ro_proto,
        function_proto,
    )?;
    let ro_from = make_fn(
        scope,
        "fromRect",
        0,
        N_DOM_RECT_RO_FROM_RECT,
        function_proto,
        false,
    )?;
    def_gc(scope, rect_ro_ctor, "fromRect", ro_from, true, true, true)?;

    let rect_proto = ordinary(scope, rect_ro_proto)?;
    brand(scope, rect_proto, string_proto, "DOMRect")?;
    for (name, get_id, set_id) in [
        ("x", N_DOM_RECT_X, N_DOM_RECT_SET_X),
        ("y", N_DOM_RECT_Y, N_DOM_RECT_SET_Y),
        ("width", N_DOM_RECT_W, N_DOM_RECT_SET_W),
        ("height", N_DOM_RECT_H, N_DOM_RECT_SET_H),
    ] {
        let getter = make_fn(
            scope,
            &format!("get {name}"),
            0,
            get_id,
            function_proto,
            false,
        )?;
        let setter = make_fn(
            scope,
            &format!("set {name}"),
            1,
            set_id,
            function_proto,
            false,
        )?;
        def_accessor_pair(scope, rect_proto, name, Some(getter), Some(setter))?;
    }
    let rect_ctor = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(crate::cell::KIND_FUNCTION);
        cell.constructable = true;
        cell.native_id = N_DOM_RECT_CTOR;
        cell.length = 0.0;
        "DOMRect".clone_into(&mut cell.name);
        cell.proto = token.field(rect_ro_ctor);
        cell
    })?;
    def_gc(
        scope,
        rect_ctor,
        "prototype",
        rect_proto,
        false,
        false,
        false,
    )?;
    def_gc(
        scope,
        rect_proto,
        "constructor",
        rect_ctor,
        true,
        false,
        true,
    )?;
    let mut_from = make_fn(
        scope,
        "fromRect",
        0,
        N_DOM_RECT_FROM_RECT,
        function_proto,
        false,
    )?;
    def_gc(scope, rect_ctor, "fromRect", mut_from, true, true, true)?;
    // Spec: WHATWG Web IDL §3.7.1: a function object has an own `length`
    // data property. Manually allocated constructors must define it too.
    crate::native::def_num(
        scope,
        rect_ctor,
        "length",
        crate::value::float_bits(0.0),
        false,
        false,
        true,
    )?;
    def_gc(scope, global, "DOMRect", rect_ctor, true, false, true)?;
    // Spec: Geometry Interfaces §3, `[LegacyWindowAlias=SVGRect]`.
    def_gc(scope, global, "SVGRect", rect_ctor, true, false, true)?;

    def_gc(
        scope,
        cache,
        KEY_RECT_RO_PROTO,
        rect_ro_proto,
        false,
        false,
        false,
    )?;
    def_gc(
        scope,
        cache,
        KEY_RECT_PROTO,
        rect_proto,
        false,
        false,
        false,
    )?;

    // 2. ResizeObserver, ResizeObserverEntry, ResizeObserverSize (Resize Observer 1 §3)
    let resize_obs_proto = ordinary(scope, object_proto)?;
    brand(scope, resize_obs_proto, string_proto, "ResizeObserver")?;
    for (name, len, id) in [
        ("observe", 1, N_RESIZE_OBSERVER_OBSERVE),
        ("unobserve", 1, N_RESIZE_OBSERVER_UNOBSERVE),
        ("disconnect", 0, N_RESIZE_OBSERVER_DISCONNECT),
    ] {
        let f = make_fn(scope, name, len, id, function_proto, false)?;
        def_gc(scope, resize_obs_proto, name, f, true, true, true)?;
    }
    bind_ctor(
        scope,
        global,
        "ResizeObserver",
        1,
        N_RESIZE_OBSERVER_CTOR,
        resize_obs_proto,
        function_proto,
    )?;

    let resize_entry_proto = ordinary(scope, object_proto)?;
    brand(
        scope,
        resize_entry_proto,
        string_proto,
        "ResizeObserverEntry",
    )?;
    bind_ctor(
        scope,
        global,
        "ResizeObserverEntry",
        0,
        N_RESIZE_OBSERVER_ENTRY_CTOR,
        resize_entry_proto,
        function_proto,
    )?;
    let resize_size_proto = ordinary(scope, object_proto)?;
    brand(scope, resize_size_proto, string_proto, "ResizeObserverSize")?;
    bind_ctor(
        scope,
        global,
        "ResizeObserverSize",
        0,
        N_RESIZE_OBSERVER_SIZE_CTOR,
        resize_size_proto,
        function_proto,
    )?;

    def_gc(
        scope,
        cache,
        KEY_RESIZE_OBS_PROTO,
        resize_obs_proto,
        false,
        false,
        false,
    )?;
    def_gc(
        scope,
        cache,
        KEY_RESIZE_ENTRY_PROTO,
        resize_entry_proto,
        false,
        false,
        false,
    )?;
    def_gc(
        scope,
        cache,
        KEY_RESIZE_SIZE_PROTO,
        resize_size_proto,
        false,
        false,
        false,
    )?;

    // 3. IntersectionObserver & IntersectionObserverEntry (Intersection Observer §2–§3)
    let intersect_obs_proto = ordinary(scope, object_proto)?;
    brand(
        scope,
        intersect_obs_proto,
        string_proto,
        "IntersectionObserver",
    )?;
    for (name, len, id) in [
        ("observe", 1, N_INTERSECTION_OBSERVER_OBSERVE),
        ("unobserve", 1, N_INTERSECTION_OBSERVER_UNOBSERVE),
        ("disconnect", 0, N_INTERSECTION_OBSERVER_DISCONNECT),
        ("takeRecords", 0, N_INTERSECTION_OBSERVER_TAKE_RECORDS),
    ] {
        let f = make_fn(scope, name, len, id, function_proto, false)?;
        def_gc(scope, intersect_obs_proto, name, f, true, true, true)?;
    }
    for (name, id) in [
        ("root", N_INTERSECTION_OBSERVER_ROOT),
        ("rootMargin", N_INTERSECTION_OBSERVER_ROOT_MARGIN),
        ("thresholds", N_INTERSECTION_OBSERVER_THRESHOLDS),
    ] {
        let getter = make_fn(scope, &format!("get {name}"), 0, id, function_proto, false)?;
        def_accessor_pair(scope, intersect_obs_proto, name, Some(getter), None)?;
    }
    bind_ctor(
        scope,
        global,
        "IntersectionObserver",
        1,
        N_INTERSECTION_OBSERVER_CTOR,
        intersect_obs_proto,
        function_proto,
    )?;

    let intersect_entry_proto = ordinary(scope, object_proto)?;
    brand(
        scope,
        intersect_entry_proto,
        string_proto,
        "IntersectionObserverEntry",
    )?;
    bind_ctor(
        scope,
        global,
        "IntersectionObserverEntry",
        1,
        N_INTERSECTION_OBSERVER_ENTRY_CTOR,
        intersect_entry_proto,
        function_proto,
    )?;
    def_gc(
        scope,
        cache,
        KEY_INTERSECT_OBS_PROTO,
        intersect_obs_proto,
        false,
        false,
        false,
    )?;
    def_gc(
        scope,
        cache,
        KEY_INTERSECT_ENTRY_PROTO,
        intersect_entry_proto,
        false,
        false,
        false,
    )?;

    let resize_list = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_ARRAY);
        cell.proto = token.field(array_proto);
        cell
    })?;
    let intersect_list = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_ARRAY);
        cell.proto = token.field(array_proto);
        cell
    })?;
    def_gc(
        scope,
        cache,
        KEY_RESIZE_LIST,
        resize_list,
        false,
        false,
        false,
    )?;
    def_gc(
        scope,
        cache,
        KEY_INTERSECT_LIST,
        intersect_list,
        false,
        false,
        false,
    )?;
    Ok(())
}

#[derive(Clone, Copy)]
enum MarginValue {
    Px(f64),
    Percent(f64),
}

impl MarginValue {
    fn resolve(self, basis: f64) -> f64 {
        match self {
            Self::Px(px) => px,
            Self::Percent(pct) => basis * (pct / 100.0),
        }
    }

    fn format(self) -> String {
        match self {
            Self::Px(px) => format!("{}px", clean_num(px)),
            Self::Percent(pct) => format!("{}%", clean_num(pct)),
        }
    }
}

fn clean_num(v: f64) -> f64 {
    if v == 0.0 { 0.0 } else { v }
}

/// Parses `IntersectionObserverInit.rootMargin` (Intersection Observer §3.2.4).
fn parse_root_margin(raw: &str) -> Option<[MarginValue; 4]> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Some([MarginValue::Px(0.0); 4]);
    }
    let tokens: Vec<&str> = trimmed.split_ascii_whitespace().collect();
    if tokens.is_empty() || tokens.len() > 4 {
        return None;
    }
    let mut parsed = Vec::with_capacity(tokens.len());
    for tok in tokens {
        let value = if let Some(num) = tok.strip_suffix('%') {
            MarginValue::Percent(num.parse::<f64>().ok().filter(|v| v.is_finite())?)
        } else {
            let num = tok.to_ascii_lowercase();
            MarginValue::Px(
                num.strip_suffix("px")?
                    .parse::<f64>()
                    .ok()
                    .filter(|v| v.is_finite())?,
            )
        };
        parsed.push(value);
    }
    Some(match parsed.as_slice() {
        [a] => [*a, *a, *a, *a],
        [a, b] => [*a, *b, *a, *b],
        [a, b, c] => [*a, *b, *c, *b],
        [a, b, c, d] => [*a, *b, *c, *d],
        _ => return None,
    })
}

impl<'gc> Interp<'gc> {
    fn obs_cache(&mut self) -> Result<Val<'gc>, Fail<'gc>> {
        let root = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_CACHE_ROOT)
            .map_err(fail_gc)?;
        Ok(Val::from_cell(root))
    }

    fn obs_proto(&mut self, key: &str) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let cache = self.obs_cache()?;
        let v = self.get_str(cache, key)?;
        v.cell
            .ok_or_else(|| host(format!("missing observer prototype {key}")))
    }

    /// Allocates a `DOMRectReadOnly` or `DOMRect` instance.
    pub(crate) fn alloc_dom_rect(
        &mut self,
        rect: ClientRect,
        mutable: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let proto = self.obs_proto(if mutable {
            KEY_RECT_PROTO
        } else {
            KEY_RECT_RO_PROTO
        })?;
        let brand_id = if mutable {
            BRAND_RECT_MUT
        } else {
            BRAND_RECT_RO
        };
        let cell = self.alloc_with(|token| {
            let mut c = JsCell::blank(KIND_ORDINARY);
            c.proto = token.field(proto);
            c.primitive_id = brand_id;
            c
        })?;
        self.def_val(
            cell,
            &PKey::Str("\0x".to_owned()),
            Val::number(rect.x),
            true,
            false,
            true,
        )?;
        self.def_val(
            cell,
            &PKey::Str("\0y".to_owned()),
            Val::number(rect.y),
            true,
            false,
            true,
        )?;
        self.def_val(
            cell,
            &PKey::Str("\0w".to_owned()),
            Val::number(rect.width),
            true,
            false,
            true,
        )?;
        self.def_val(
            cell,
            &PKey::Str("\0h".to_owned()),
            Val::number(rect.height),
            true,
            false,
            true,
        )?;
        Ok(Val::from_cell(cell))
    }

    fn dom_rect_construct(
        &mut self,
        args: &[Val<'gc>],
        new_target: Val<'gc>,
        construct: bool,
        mutable: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !construct {
            return Err(self.type_error("DOMRect constructor requires 'new'"));
        }
        let mut num_arg = |idx: usize| -> Result<f64, Fail<'gc>> {
            match args.get(idx).copied() {
                Some(v) if !self.is_undefined(v) => self.to_number(v),
                _ => Ok(0.0),
            }
        };
        let x = num_arg(0)?;
        let y = num_arg(1)?;
        let width = num_arg(2)?;
        let height = num_arg(3)?;
        let val = self.alloc_dom_rect(
            ClientRect {
                x,
                y,
                width,
                height,
            },
            mutable,
        )?;
        apply_new_target(self, val, new_target)
    }

    fn dom_rect_from_rect(
        &mut self,
        other: Val<'gc>,
        mutable: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let (x, y, width, height) = if self.is_nullish(other) {
            (0.0, 0.0, 0.0, 0.0)
        } else if self.is_object(other)? {
            let mut prop = |k: &str| -> Result<f64, Fail<'gc>> {
                let v = self.get_str(other, k)?;
                if self.is_undefined(v) {
                    Ok(0.0)
                } else {
                    self.to_number(v)
                }
            };
            (prop("x")?, prop("y")?, prop("width")?, prop("height")?)
        } else {
            return Err(self.type_error("fromRect parameter 1 is not an object"));
        };
        self.alloc_dom_rect(
            ClientRect {
                x,
                y,
                width,
                height,
            },
            mutable,
        )
    }

    fn dom_rect_values(
        &mut self,
        this: Val<'gc>,
        require_mutable: bool,
    ) -> Result<(Gc<'gc, JsCell>, f64, f64, f64, f64), Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        let brand_id = self.scope.get(cell).map_err(fail_gc)?.primitive_id;
        let ok = if require_mutable {
            brand_id == BRAND_RECT_MUT
        } else {
            brand_id == BRAND_RECT_RO || brand_id == BRAND_RECT_MUT
        };
        if !ok {
            return Err(self.type_error("Illegal invocation"));
        }
        let obj = Val::from_cell(cell);
        let x = self.number_property(obj, "\0x")?;
        let y = self.number_property(obj, "\0y")?;
        let w = self.number_property(obj, "\0w")?;
        let h = self.number_property(obj, "\0h")?;
        Ok((cell, x, y, w, h))
    }

    fn dom_rect_get(&mut self, this: Val<'gc>, id: u32) -> Result<Val<'gc>, Fail<'gc>> {
        let (_, x, y, w, h) = self.dom_rect_values(this, false)?;
        let out = match id {
            N_DOM_RECT_X => x,
            N_DOM_RECT_Y => y,
            N_DOM_RECT_W => w,
            N_DOM_RECT_H => h,
            N_DOM_RECT_TOP => y.min(y + h),
            N_DOM_RECT_RIGHT => x.max(x + w),
            N_DOM_RECT_BOTTOM => y.max(y + h),
            N_DOM_RECT_LEFT => x.min(x + w),
            _ => 0.0,
        };
        Ok(Val::number(out))
    }

    fn dom_rect_set(
        &mut self,
        this: Val<'gc>,
        id: u32,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let (cell, _, _, _, _) = self.dom_rect_values(this, true)?;
        let n = self.to_number(value)?;
        let slot = match id {
            N_DOM_RECT_SET_X => "\0x",
            N_DOM_RECT_SET_Y => "\0y",
            N_DOM_RECT_SET_W => "\0w",
            N_DOM_RECT_SET_H => "\0h",
            _ => return Ok(Val::undef()),
        };
        self.set_str(Val::from_cell(cell), slot, Val::number(n), true)?;
        Ok(Val::undef())
    }

    fn dom_rect_to_json(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let (_, x, y, w, h) = self.dom_rect_values(this, false)?;
        let out = self.new_object()?;
        for (name, val) in [
            ("x", x),
            ("y", y),
            ("width", w),
            ("height", h),
            ("top", y.min(y + h)),
            ("right", x.max(x + w)),
            ("bottom", y.max(y + h)),
            ("left", x.min(x + w)),
        ] {
            self.create_data_str(out, name, Val::number(val))?;
        }
        Ok(out)
    }

    fn schedule_layout_observers(&mut self) -> Result<(), Fail<'gc>> {
        self.last_observer_layout_rev = None;
        let cache = self.obs_cache()?;
        let delivering = self.get_str(cache, KEY_OBSERVER_DELIVERING)?;
        if self.as_bool(delivering) == Some(true) {
            return Ok(());
        }
        let flag = self.get_str(cache, KEY_OBSERVER_SCHEDULED)?;
        if self.as_bool(flag) == Some(true) {
            return Ok(());
        }
        self.set_str(cache, KEY_OBSERVER_SCHEDULED, Val::bool(true), true)?;
        self.microtasks.push_back(Microtask::LayoutObservers);
        Ok(())
    }

    // --- ResizeObserver (Resize Observer 1 §3) ---

    fn resize_observer_cell(&mut self, this: Val<'gc>) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.scope.get(cell).map_err(fail_gc)?.primitive_id != BRAND_RESIZE_OBSERVER {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(cell)
    }

    fn resize_observer_construct(
        &mut self,
        callback: Val<'gc>,
        arg_count: usize,
        new_target: Val<'gc>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !construct {
            return Err(self.type_error("Constructor ResizeObserver requires 'new'"));
        }
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        if !self.is_callable(callback)? {
            return Err(self.type_error("ResizeObserver callback must be a function"));
        }
        let proto = self.obs_proto(KEY_RESIZE_OBS_PROTO)?;
        let targets = self.new_array()?;
        let cell = self.alloc_with(|token| {
            let mut c = JsCell::blank(KIND_ORDINARY);
            c.proto = token.field(proto);
            c.primitive_id = BRAND_RESIZE_OBSERVER;
            c
        })?;
        self.def_val(
            cell,
            &PKey::Str("\0cb".to_owned()),
            callback,
            true,
            false,
            true,
        )?;
        self.def_val(
            cell,
            &PKey::Str("\0targets".to_owned()),
            targets,
            true,
            false,
            true,
        )?;
        let obs = apply_new_target(self, Val::from_cell(cell), new_target)?;
        let cache = self.obs_cache()?;
        let list = self.get_str(cache, KEY_RESIZE_LIST)?;
        let len = self.length_of_array_like(list)? as usize;
        self.set_str(list, &len.to_string(), obs, true)?;
        Ok(obs)
    }

    fn resize_observer_observe(
        &mut self,
        this: Val<'gc>,
        target: Val<'gc>,
        options: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.resize_observer_cell(this)?;
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        let handle = self.dom_element_handle(target)?;
        let box_opt = if arg_count < 2 || self.is_nullish(options) {
            "content-box".to_owned()
        } else if self.is_object(options)? {
            let raw = self.get_str(options, "box")?;
            if self.is_undefined(raw) {
                "content-box".to_owned()
            } else {
                let s = self.to_string(raw)?;
                if !matches!(
                    s.as_str(),
                    "content-box" | "border-box" | "device-pixel-content-box"
                ) {
                    return Err(self.type_error(&format!(
                        "Failed to execute 'observe' on 'ResizeObserver': '{s}' is not a valid ResizeObserverBoxOptions value"
                    )));
                }
                s
            }
        } else {
            return Err(self.type_error("ResizeObserverOptions must be an object"));
        };

        let targets = self.get_str(Val::from_cell(cell), "\0targets")?;
        let len = self.length_of_array_like(targets)? as usize;
        let fresh = self.new_array()?;
        let mut out_idx = 0usize;
        for i in 0..len {
            let entry = self.get_str(targets, &i.to_string())?;
            if entry.cell.is_none() {
                continue;
            }
            let h = self.get_str(entry, "handle")?;
            if self.primitive_string(h)?.as_deref() != Some(&handle.to_string()) {
                self.set_str(fresh, &out_idx.to_string(), entry, true)?;
                out_idx += 1;
            }
        }
        let rec = self.new_object()?;
        let h_str = self.new_string(&handle.to_string())?;
        let b_str = self.new_string(&box_opt)?;
        self.set_str(rec, "handle", h_str, true)?;
        self.set_str(rec, "target", target, true)?;
        self.set_str(rec, "box", b_str, true)?;
        self.set_str(rec, "notified", Val::bool(false), true)?;
        self.set_str(fresh, &out_idx.to_string(), rec, true)?;
        self.set_str(Val::from_cell(cell), "\0targets", fresh, true)?;
        self.schedule_layout_observers()?;
        Ok(Val::undef())
    }

    fn resize_observer_unobserve(
        &mut self,
        this: Val<'gc>,
        target: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.resize_observer_cell(this)?;
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        let handle = self.dom_element_handle(target)?;
        let targets = self.get_str(Val::from_cell(cell), "\0targets")?;
        let len = self.length_of_array_like(targets)? as usize;
        let fresh = self.new_array()?;
        let mut out_idx = 0usize;
        for i in 0..len {
            let entry = self.get_str(targets, &i.to_string())?;
            if entry.cell.is_none() {
                continue;
            }
            let h = self.get_str(entry, "handle")?;
            if self.primitive_string(h)?.as_deref() == Some(&handle.to_string()) {
                continue;
            }
            self.set_str(fresh, &out_idx.to_string(), entry, true)?;
            out_idx += 1;
        }
        self.set_str(Val::from_cell(cell), "\0targets", fresh, true)?;
        Ok(Val::undef())
    }

    fn resize_observer_disconnect(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.resize_observer_cell(this)?;
        let fresh = self.new_array()?;
        self.set_str(Val::from_cell(cell), "\0targets", fresh, true)?;
        Ok(Val::undef())
    }

    fn make_resize_size_array(
        &mut self,
        inline_size: f64,
        block_size: f64,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let proto = self.obs_proto(KEY_RESIZE_SIZE_PROTO)?;
        let size_cell = self.alloc_with(|token| {
            let mut c = JsCell::blank(KIND_ORDINARY);
            c.proto = token.field(proto);
            c
        })?;
        self.def_val(
            size_cell,
            &PKey::Str("inlineSize".to_owned()),
            Val::number(inline_size),
            false,
            true,
            true,
        )?;
        self.def_val(
            size_cell,
            &PKey::Str("blockSize".to_owned()),
            Val::number(block_size),
            false,
            true,
            true,
        )?;
        let arr = self.new_array()?;
        self.set_str(arr, "0", Val::from_cell(size_cell), true)?;
        Ok(arr)
    }

    // --- IntersectionObserver (Intersection Observer §2–§3) ---

    fn intersection_observer_cell(&mut self, this: Val<'gc>) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.scope.get(cell).map_err(fail_gc)?.primitive_id != BRAND_INTERSECTION_OBSERVER {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(cell)
    }

    fn intersection_observer_prop(
        &mut self,
        this: Val<'gc>,
        key: &str,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.intersection_observer_cell(this)?;
        self.get_str(Val::from_cell(cell), key)
    }

    fn intersection_observer_construct(
        &mut self,
        callback: Val<'gc>,
        options: Val<'gc>,
        arg_count: usize,
        new_target: Val<'gc>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !construct {
            return Err(self.type_error("Constructor IntersectionObserver requires 'new'"));
        }
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        if !self.is_callable(callback)? {
            return Err(self.type_error("IntersectionObserver callback must be a function"));
        }

        let mut root_val = Val::null();
        let mut root_handle_str = String::new();
        let mut margins = [MarginValue::Px(0.0); 4];
        let mut thresholds = vec![0.0_f64];

        if arg_count >= 2 && !self.is_nullish(options) {
            if !self.is_object(options)? {
                return Err(self.type_error("IntersectionObserverInit must be an object"));
            }
            let r = self.get_str(options, "root")?;
            if !self.is_nullish(r) {
                let h = self.dom_handle(r)?;
                let nt = self.dom_host_call(|host| host.node_type(h))?;
                if nt != 1 && nt != 9 {
                    return Err(
                        self.type_error("IntersectionObserver root must be an Element or Document")
                    );
                }
                root_val = r;
                root_handle_str = h.to_string();
            }
            let rm = self.get_str(options, "rootMargin")?;
            if !self.is_undefined(rm) {
                let rm_str = self.to_string(rm)?;
                let Some(parsed) = parse_root_margin(&rm_str) else {
                    return Err(self.dom_exception(
                        "SyntaxError",
                        "rootMargin must be specified in pixels or percent.",
                    ));
                };
                margins = parsed;
            }
            let th = self.get_str(options, "threshold")?;
            let th = if self.is_undefined(th) {
                self.get_str(options, "thresholds")?
            } else {
                th
            };
            if !self.is_undefined(th) {
                let mut parsed_th = Vec::new();
                if self.is_array(th)? || self.is_object(th)? {
                    let len = self.length_of_array_like(th)? as usize;
                    for i in 0..len {
                        let item = self.get_str(th, &i.to_string())?;
                        let n = self.to_number(item)?;
                        if !n.is_finite() {
                            return Err(self.type_error(
                                "Failed to construct 'IntersectionObserver': threshold value is non-finite",
                            ));
                        }
                        if !(0.0..=1.0).contains(&n) {
                            return Err(self.range_error(
                                "Threshold values must be numbers between 0.0 and 1.0",
                            ));
                        }
                        parsed_th.push(clean_num(n));
                    }
                } else {
                    let n = self.to_number(th)?;
                    if !n.is_finite() {
                        return Err(self.type_error(
                            "Failed to construct 'IntersectionObserver': threshold value is non-finite",
                        ));
                    }
                    if !(0.0..=1.0).contains(&n) {
                        return Err(self
                            .range_error("Threshold values must be numbers between 0.0 and 1.0"));
                    }
                    parsed_th.push(clean_num(n));
                }
                if parsed_th.is_empty() {
                    parsed_th.push(0.0);
                }
                parsed_th.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
                parsed_th.dedup_by(|a, b| (*a - *b).abs() <= f64::EPSILON);
                thresholds = parsed_th;
            }
        }

        let canonical_margin = format!(
            "{} {} {} {}",
            margins[0].format(),
            margins[1].format(),
            margins[2].format(),
            margins[3].format()
        );
        let margin_str_val = self.new_string(&canonical_margin)?;
        let root_h_val = self.new_string(&root_handle_str)?;
        let th_arr = self.new_array()?;
        for (idx, t) in thresholds.iter().enumerate() {
            self.set_str(th_arr, &idx.to_string(), Val::number(*t), true)?;
        }
        let targets = self.new_array()?;
        let queued_entries = self.new_array()?;

        let proto = self.obs_proto(KEY_INTERSECT_OBS_PROTO)?;
        let cell = self.alloc_with(|token| {
            let mut c = JsCell::blank(KIND_ORDINARY);
            c.proto = token.field(proto);
            c.primitive_id = BRAND_INTERSECTION_OBSERVER;
            c.text = canonical_margin;
            c
        })?;
        self.def_val(
            cell,
            &PKey::Str("\0cb".to_owned()),
            callback,
            true,
            false,
            true,
        )?;
        self.def_val(
            cell,
            &PKey::Str("\0root".to_owned()),
            root_val,
            false,
            false,
            true,
        )?;
        self.def_val(
            cell,
            &PKey::Str("\0rootHandle".to_owned()),
            root_h_val,
            false,
            false,
            true,
        )?;
        self.def_val(
            cell,
            &PKey::Str("\0rootMargin".to_owned()),
            margin_str_val,
            false,
            false,
            true,
        )?;
        self.def_val(
            cell,
            &PKey::Str("\0thresholds".to_owned()),
            th_arr,
            false,
            false,
            true,
        )?;
        self.def_val(
            cell,
            &PKey::Str("\0targets".to_owned()),
            targets,
            true,
            false,
            true,
        )?;
        self.def_val(
            cell,
            &PKey::Str("\0records".to_owned()),
            queued_entries,
            true,
            false,
            true,
        )?;

        let obs = apply_new_target(self, Val::from_cell(cell), new_target)?;
        let cache = self.obs_cache()?;
        let list = self.get_str(cache, KEY_INTERSECT_LIST)?;
        let len = self.length_of_array_like(list)? as usize;
        self.set_str(list, &len.to_string(), obs, true)?;
        Ok(obs)
    }

    fn intersection_observer_observe(
        &mut self,
        this: Val<'gc>,
        target: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.intersection_observer_cell(this)?;
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        let handle = self.dom_element_handle(target)?;
        let targets = self.get_str(Val::from_cell(cell), "\0targets")?;
        let len = self.length_of_array_like(targets)? as usize;
        for i in 0..len {
            let entry = self.get_str(targets, &i.to_string())?;
            if entry.cell.is_none() {
                continue;
            }
            let h = self.get_str(entry, "handle")?;
            if self.primitive_string(h)?.as_deref() == Some(&handle.to_string()) {
                return Ok(Val::undef());
            }
        }
        let rec = self.new_object()?;
        let h_str = self.new_string(&handle.to_string())?;
        self.set_str(rec, "handle", h_str, true)?;
        self.set_str(rec, "target", target, true)?;
        self.set_str(rec, "lastIdx", Val::number(-1.0), true)?;
        self.set_str(rec, "lastIntersecting", Val::bool(false), true)?;
        self.set_str(targets, &len.to_string(), rec, true)?;
        self.schedule_layout_observers()?;
        Ok(Val::undef())
    }

    fn intersection_observer_unobserve(
        &mut self,
        this: Val<'gc>,
        target: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.intersection_observer_cell(this)?;
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        let handle = self.dom_element_handle(target)?;
        let targets = self.get_str(Val::from_cell(cell), "\0targets")?;
        let len = self.length_of_array_like(targets)? as usize;
        let fresh = self.new_array()?;
        let mut out = 0usize;
        for i in 0..len {
            let entry = self.get_str(targets, &i.to_string())?;
            if entry.cell.is_none() {
                continue;
            }
            let h = self.get_str(entry, "handle")?;
            if self.primitive_string(h)?.as_deref() == Some(&handle.to_string()) {
                continue;
            }
            self.set_str(fresh, &out.to_string(), entry, true)?;
            out += 1;
        }
        self.set_str(Val::from_cell(cell), "\0targets", fresh, true)?;
        Ok(Val::undef())
    }

    fn intersection_observer_disconnect(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.intersection_observer_cell(this)?;
        let fresh_targets = self.new_array()?;
        let fresh_records = self.new_array()?;
        self.set_str(Val::from_cell(cell), "\0targets", fresh_targets, true)?;
        self.set_str(Val::from_cell(cell), "\0records", fresh_records, true)?;
        Ok(Val::undef())
    }

    fn intersection_observer_take_records(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.intersection_observer_cell(this)?;
        let records = self.get_str(Val::from_cell(cell), "\0records")?;
        let fresh = self.new_array()?;
        self.set_str(Val::from_cell(cell), "\0records", fresh, true)?;
        Ok(records)
    }

    fn intersection_observer_entry_construct(
        &mut self,
        init: Val<'gc>,
        arg_count: usize,
        new_target: Val<'gc>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !construct {
            return Err(self.type_error("Constructor IntersectionObserverEntry requires 'new'"));
        }
        if arg_count == 0 || !self.is_object(init)? {
            return Err(self.type_error(
                "IntersectionObserverEntry constructor requires an IntersectionObserverEntryInit object",
            ));
        }
        let req_prop = |vm: &mut Self, name: &str| -> Result<Val<'gc>, Fail<'gc>> {
            let v = vm.get_str(init, name)?;
            if vm.is_undefined(v) {
                Err(vm.type_error(&format!("Missing required member '{name}'")))
            } else {
                Ok(v)
            }
        };
        let time_v = req_prop(self, "time")?;
        let time_num = self.to_number(time_v)?;
        if !time_num.is_finite() {
            return Err(self.type_error("'time' must be a finite number"));
        }
        let rb_v = req_prop(self, "rootBounds")?;
        let rb_obj = if self.is_nullish(rb_v) {
            Val::null()
        } else {
            self.dom_rect_from_rect(rb_v, false)?
        };
        let bcr_v = req_prop(self, "boundingClientRect")?;
        let bcr_obj = self.dom_rect_from_rect(bcr_v, false)?;
        let ir_v = req_prop(self, "intersectionRect")?;
        let ir_obj = self.dom_rect_from_rect(ir_v, false)?;
        let is_inter_v = req_prop(self, "isIntersecting")?;
        let is_inter = self.to_boolean(is_inter_v)?;
        let ratio_v = req_prop(self, "intersectionRatio")?;
        let ratio_num = self.to_number(ratio_v)?;
        if !ratio_num.is_finite() {
            return Err(self.type_error("'intersectionRatio' must be a finite number"));
        }
        let target_v = req_prop(self, "target")?;
        let _ = self.dom_element_handle(target_v)?;

        let entry_proto = self.obs_proto(KEY_INTERSECT_ENTRY_PROTO)?;
        let entry_cell = self.alloc_with(|token| {
            let mut c = JsCell::blank(KIND_ORDINARY);
            c.proto = token.field(entry_proto);
            c
        })?;
        for (k, v) in [
            ("time", Val::number(time_num)),
            ("rootBounds", rb_obj),
            ("boundingClientRect", bcr_obj),
            ("intersectionRect", ir_obj),
            ("isIntersecting", Val::bool(is_inter)),
            ("intersectionRatio", Val::number(ratio_num)),
            ("target", target_v),
        ] {
            self.def_val(entry_cell, &PKey::Str(k.to_owned()), v, false, true, true)?;
        }
        apply_new_target(self, Val::from_cell(entry_cell), new_target)
    }

    fn observer_deadline_elapsed(&self) -> bool {
        let now = std::time::Instant::now();
        self.task_deadline.is_some_and(|deadline| now >= deadline)
            || self.eval_deadline.is_some_and(|deadline| now >= deadline)
    }

    /// Evaluates and delivers all pending `ResizeObserver` and
    /// `IntersectionObserver` observations.
    ///
    /// Spec: Resize Observer 1 §3.4 (gather active observations across all
    /// observers before broadcasting), Intersection Observer §2.4 (update
    /// intersection observations before notifying observers).
    pub(crate) fn deliver_layout_observers(&mut self) -> Result<(), Fail<'gc>> {
        if self.dom_host.is_none() || self.observer_deadline_elapsed() {
            return Ok(());
        }
        let Ok(cache_cell) = self.scope.handle_from_named_root::<JsCell>(DOM_CACHE_ROOT) else {
            return Ok(());
        };
        let cache = Val::from_cell(cache_cell);
        self.with_native_roots(|vm| {
            let cache_root = vm.root_native(cache);
            let resize_list = vm.get_str(cache_root.get(vm), KEY_RESIZE_LIST)?;
            let has_resize =
                resize_list.cell.is_some() && vm.length_of_array_like(resize_list)? as usize > 0;
            let has_intersect = if has_resize {
                false
            } else {
                let intersect_list = vm.get_str(cache_root.get(vm), KEY_INTERSECT_LIST)?;
                intersect_list.cell.is_some()
                    && vm.length_of_array_like(intersect_list)? as usize > 0
            };
            if !has_resize && !has_intersect {
                let scheduled = vm.get_str(cache_root.get(vm), KEY_OBSERVER_SCHEDULED)?;
                if vm.as_bool(scheduled) == Some(true) {
                    vm.set_str(
                        cache_root.get(vm),
                        KEY_OBSERVER_SCHEDULED,
                        Val::bool(false),
                        true,
                    )?;
                }
                return Ok(());
            }
            let scheduled_val = vm.get_str(cache_root.get(vm), KEY_OBSERVER_SCHEDULED)?;
            let scheduled = vm.as_bool(scheduled_val) == Some(true);
            let current_rev = vm
                .dom_host
                .as_deref()
                .and_then(crate::DomHost::layout_revision);
            if !scheduled
                && let Some(rev) = current_rev
                && vm.last_observer_layout_rev == Some(rev)
            {
                return Ok(());
            }
            // Record the pre-delivery revision before Phase 2 callbacks run: if a
            // callback mutates DOM/style/scroll, the host's revision advances past
            // `current_rev` so the next rendering update still re-evaluates.
            vm.last_observer_layout_rev = current_rev;
            vm.set_str(
                cache_root.get(vm),
                KEY_OBSERVER_SCHEDULED,
                Val::bool(false),
                true,
            )?;
            vm.set_str(
                cache_root.get(vm),
                KEY_OBSERVER_DELIVERING,
                Val::bool(true),
                true,
            )?;
            let res = vm
                .deliver_resize_observers()
                .and_then(|()| vm.deliver_intersection_observers());
            if vm.observer_deadline_elapsed() {
                vm.last_observer_layout_rev = None;
            }
            vm.set_str(
                cache_root.get(vm),
                KEY_OBSERVER_DELIVERING,
                Val::bool(false),
                true,
            )?;
            res
        })
    }

    fn deliver_resize_observers(&mut self) -> Result<(), Fail<'gc>> {
        let cache = self.obs_cache()?;
        let list = self.get_str(cache, KEY_RESIZE_LIST)?;
        if list.cell.is_none() {
            return Ok(());
        }
        self.with_native_roots(|vm| {
            let list_root = vm.root_native(list);
            let count = vm.length_of_array_like(list_root.get(vm))? as usize;
            if count == 0 {
                return Ok(());
            }
            let entry_proto = vm.obs_proto(KEY_RESIZE_ENTRY_PROTO)?;
            let entry_proto_root = vm.root_cell(entry_proto);
            let pending_obs = vm.new_array()?;
            let pending_obs_root = vm.root_native(pending_obs);
            let pending_entries = vm.new_array()?;
            let pending_entries_root = vm.root_native(pending_entries);
            let mut pending_len = 0usize;

            // Phase 1 (Resize Observer 1 §3.4 "gather active observations"):
            // sample every observer against one shared cached layout before
            // invoking any user callbacks that could invalidate layout.
            for idx in 0..count {
                if vm.observer_deadline_elapsed() {
                    break;
                }
                vm.with_native_roots(|vm| {
                    let obs = vm.get_str(list_root.get(vm), &idx.to_string())?;
                    if obs.cell.is_none() {
                        return Ok(());
                    }
                    let obs_root = vm.root_native(obs);
                    let targets = vm.get_str(obs_root.get(vm), "\0targets")?;
                    let targets_root = vm.root_native(targets);
                    let t_len = vm.length_of_array_like(targets_root.get(vm))? as usize;
                    if t_len == 0 {
                        return Ok(());
                    }
                    let entries = vm.new_array()?;
                    let entries_root = vm.root_native(entries);
                    let mut e_count = 0usize;
                    for ti in 0..t_len {
                        let rec = vm.get_str(targets_root.get(vm), &ti.to_string())?;
                        if rec.cell.is_none() {
                            continue;
                        }
                        if let Some(entry_val) =
                            vm.sample_resize_target(rec, entry_proto_root.get(vm))?
                        {
                            vm.set_str(
                                entries_root.get(vm),
                                &e_count.to_string(),
                                entry_val,
                                true,
                            )?;
                            e_count += 1;
                        }
                    }
                    if e_count > 0 {
                        let p_key = pending_len.to_string();
                        vm.set_str(pending_obs_root.get(vm), &p_key, obs_root.get(vm), true)?;
                        vm.set_str(
                            pending_entries_root.get(vm),
                            &p_key,
                            entries_root.get(vm),
                            true,
                        )?;
                        pending_len += 1;
                    }
                    Ok(())
                })?;
            }

            // Phase 2 (Resize Observer 1 §3.4 "broadcast active observations"):
            // invoke callbacks after all observations have been gathered.
            for pi in 0..pending_len {
                if vm.observer_deadline_elapsed() {
                    break;
                }
                vm.with_native_roots(|vm| {
                    let p_key = pi.to_string();
                    let obs_val = vm.get_str(pending_obs_root.get(vm), &p_key)?;
                    let obs_root = vm.root_native(obs_val);
                    let entries_val = vm.get_str(pending_entries_root.get(vm), &p_key)?;
                    let entries_root = vm.root_native(entries_val);
                    let cb = vm.get_str(obs_root.get(vm), "\0cb")?;
                    let cb_root = vm.root_native(cb);
                    if vm.is_callable(cb_root.get(vm))? {
                        let obs_now = obs_root.get(vm);
                        let entries_now = entries_root.get(vm);
                        match vm.call_value(
                            cb_root.get(vm),
                            obs_now,
                            &[entries_now, obs_now],
                            CallMode::Call,
                        ) {
                            Ok(_) => {}
                            Err(Fail::Throw(err)) => vm.record_observer_throw(err)?,
                            Err(fail) => return Err(fail),
                        }
                    }
                    Ok(())
                })?;
            }
            Ok(())
        })
    }

    fn sample_resize_target(
        &mut self,
        rec: Val<'gc>,
        entry_proto: Gc<'gc, JsCell>,
    ) -> Result<Option<Val<'gc>>, Fail<'gc>> {
        self.with_native_roots(|vm| {
            let rec_root = vm.root_native(rec);
            let entry_proto_root = vm.root_cell(entry_proto);
            let h_val = vm.get_str(rec_root.get(vm), "handle")?;
            let Some(handle) = vm
                .primitive_string(h_val)?
                .and_then(|s| s.parse::<u64>().ok())
            else {
                return Ok(None);
            };
            let connected = vm.is_connected_to_document(handle)?;
            let metrics = if connected {
                vm.dom_host_call_raw(|host| host.layout_box_metrics(handle))
                    .unwrap_or(crate::LayoutBoxMetrics::EMPTY)
            } else {
                crate::LayoutBoxMetrics::EMPTY
            };
            let (c_rect, b_inline, b_block, c_inline, c_block) =
                if !connected || !metrics.has_box || (metrics.is_inline && !metrics.is_svg) {
                    (ClientRect::EMPTY, 0.0, 0.0, 0.0, 0.0)
                } else if metrics.is_svg && metrics.is_inline {
                    let w = metrics.border_box.width;
                    let h = metrics.border_box.height;
                    (
                        ClientRect {
                            x: 0.0,
                            y: 0.0,
                            width: w,
                            height: h,
                        },
                        w,
                        h,
                        w,
                        h,
                    )
                } else {
                    let cw = (metrics.border_box.width
                        - metrics.border_left
                        - metrics.border_right
                        - metrics.padding_left
                        - metrics.padding_right)
                        .max(0.0);
                    let ch = (metrics.border_box.height
                        - metrics.border_top
                        - metrics.border_bottom
                        - metrics.padding_top
                        - metrics.padding_bottom)
                        .max(0.0);
                    let bw = metrics.border_box.width.max(0.0);
                    let bh = metrics.border_box.height.max(0.0);
                    let (bi, bb, ci, cb) = if metrics.vertical_writing_mode {
                        (bh, bw, ch, cw)
                    } else {
                        (bw, bh, cw, ch)
                    };
                    (
                        ClientRect {
                            x: metrics.padding_left,
                            y: metrics.padding_top,
                            width: cw,
                            height: ch,
                        },
                        bi,
                        bb,
                        ci,
                        cb,
                    )
                };
            let dp_inline = c_inline.round() + 0.0;
            let dp_block = c_block.round() + 0.0;
            let box_val = vm.get_str(rec_root.get(vm), "box")?;
            let box_opt = vm
                .primitive_string(box_val)?
                .unwrap_or_else(|| "content-box".to_owned());
            let (obs_inline, obs_block) = match box_opt.as_str() {
                "border-box" => (b_inline, b_block),
                "device-pixel-content-box" => (dp_inline, dp_block),
                _ => (c_inline, c_block),
            };
            let notified_val = vm.get_str(rec_root.get(vm), "notified")?;
            if vm.as_bool(notified_val) == Some(true) {
                let prev_w = vm.number_property(rec_root.get(vm), "lastW")?;
                let prev_h = vm.number_property(rec_root.get(vm), "lastH")?;
                if (prev_w - obs_inline).abs() <= 1e-6 && (prev_h - obs_block).abs() <= 1e-6 {
                    return Ok(None);
                }
            }
            vm.set_str(rec_root.get(vm), "notified", Val::bool(true), true)?;
            vm.set_str(rec_root.get(vm), "lastW", Val::number(obs_inline), true)?;
            vm.set_str(rec_root.get(vm), "lastH", Val::number(obs_block), true)?;

            let target_obj = vm.get_str(rec_root.get(vm), "target")?;
            let target_root = vm.root_native(target_obj);
            let content_rect = vm.alloc_dom_rect(c_rect, false)?;
            let content_rect_root = vm.root_native(content_rect);
            let border_box = vm.make_resize_size_array(b_inline, b_block)?;
            let border_box_root = vm.root_native(border_box);
            let content_box = vm.make_resize_size_array(c_inline, c_block)?;
            let content_box_root = vm.root_native(content_box);
            let dp_box = vm.make_resize_size_array(dp_inline, dp_block)?;
            let dp_box_root = vm.root_native(dp_box);
            let proto_now = entry_proto_root.get(vm);
            let entry_cell = vm.alloc_with(|token| {
                let mut c = JsCell::blank(KIND_ORDINARY);
                c.proto = token.field(proto_now);
                c
            })?;
            let entry_root = vm.root_cell(entry_cell);
            for (k, val_root) in [
                ("target", target_root),
                ("contentRect", content_rect_root),
                ("borderBoxSize", border_box_root),
                ("contentBoxSize", content_box_root),
                ("devicePixelContentBoxSize", dp_box_root),
            ] {
                let val = val_root.get(vm);
                vm.def_val(
                    entry_root.get(vm),
                    &PKey::Str(k.to_owned()),
                    val,
                    false,
                    true,
                    true,
                )?;
            }
            Ok(Some(Val::from_cell(entry_root.get(vm))))
        })
    }

    pub(crate) fn is_connected_to_document(&mut self, handle: u64) -> Result<bool, Fail<'gc>> {
        let doc = self.dom_host_call_raw(|h| Ok(h.handle_of_document()))?;
        let mut cursor = Some(handle);
        let mut depth = 0usize;
        while let Some(cur) = cursor {
            if cur == doc {
                return Ok(true);
            }
            if depth > 512 {
                break;
            }
            depth += 1;
            if let Some(next) = self.dom_host_call_raw(|h| h.parent(cur))? {
                cursor = Some(next);
            } else if let Some(info) = self.dom_host_call_raw(|h| h.shadow_root_info(cur))? {
                cursor = Some(info.host);
            } else {
                cursor = None;
            }
        }
        Ok(false)
    }

    fn resolve_intersection_root_rect(
        &mut self,
        root_handle: Option<u64>,
        margins: &[MarginValue; 4],
    ) -> Result<(bool, ClientRect), Fail<'gc>> {
        let (root_ok, base_root) = if let Some(rh) = root_handle {
            let nt = self.dom_host_call_raw(|h| h.node_type(rh)).unwrap_or(0);
            if nt == 9 {
                let (vw, vh) = self.dom_host_call_raw(|h| Ok(h.viewport_size()))?;
                (
                    true,
                    ClientRect {
                        x: 0.0,
                        y: 0.0,
                        width: vw,
                        height: vh,
                    },
                )
            } else {
                let conn = self.is_connected_to_document(rh)?;
                let rm = if conn {
                    self.dom_host_call_raw(|h| h.layout_box_metrics(rh))
                        .unwrap_or(crate::LayoutBoxMetrics::EMPTY)
                } else {
                    crate::LayoutBoxMetrics::EMPTY
                };
                if !conn || !rm.has_box {
                    (false, ClientRect::EMPTY)
                } else {
                    let bcr = self
                        .dom_host_call_raw(|h| h.bounding_client_rect(rh))
                        .unwrap_or(ClientRect::EMPTY);
                    let rect = if rm.clips_overflow {
                        ClientRect {
                            x: bcr.x + rm.border_left,
                            y: bcr.y + rm.border_top,
                            width: (bcr.width - rm.border_left - rm.border_right).max(0.0),
                            height: (bcr.height - rm.border_top - rm.border_bottom).max(0.0),
                        }
                    } else {
                        bcr
                    };
                    (true, rect)
                }
            }
        } else {
            let (vw, vh) = self.dom_host_call_raw(|h| Ok(h.viewport_size()))?;
            (
                true,
                ClientRect {
                    x: 0.0,
                    y: 0.0,
                    width: vw,
                    height: vh,
                },
            )
        };
        if !root_ok {
            return Ok((false, ClientRect::EMPTY));
        }
        let top_m = margins[0].resolve(base_root.height);
        let right_m = margins[1].resolve(base_root.width);
        let bottom_m = margins[2].resolve(base_root.height);
        let left_m = margins[3].resolve(base_root.width);
        Ok((
            true,
            ClientRect {
                x: base_root.x - left_m,
                y: base_root.y - top_m,
                width: (base_root.width + left_m + right_m).max(0.0),
                height: (base_root.height + top_m + bottom_m).max(0.0),
            },
        ))
    }

    fn sample_intersection_observer(&mut self, obs: Val<'gc>) -> Result<usize, Fail<'gc>> {
        let Some(obs_cell) = obs.cell else {
            return Ok(0);
        };
        let margin_text = self.scope.get(obs_cell).map_err(fail_gc)?.text.clone();
        let margins = parse_root_margin(&margin_text).unwrap_or([MarginValue::Px(0.0); 4]);
        self.with_native_roots(|vm| {
            let obs_root = vm.root_native(obs);
            let root_h_val = vm.get_str(obs_root.get(vm), "\0rootHandle")?;
            let root_handle = vm
                .primitive_string(root_h_val)?
                .filter(|s| !s.is_empty())
                .and_then(|s| s.parse::<u64>().ok());

            let (root_ok, full_root_bounds) =
                vm.resolve_intersection_root_rect(root_handle, &margins)?;

            let th_arr = vm.get_str(obs_root.get(vm), "\0thresholds")?;
            let th_arr_root = vm.root_native(th_arr);
            let th_len = vm.length_of_array_like(th_arr_root.get(vm))? as usize;
            let mut thresholds = Vec::with_capacity(th_len);
            for i in 0..th_len {
                thresholds.push(vm.number_property(th_arr_root.get(vm), &i.to_string())?);
            }

            let targets = vm.get_str(obs_root.get(vm), "\0targets")?;
            let targets_root = vm.root_native(targets);
            let t_len = vm.length_of_array_like(targets_root.get(vm))? as usize;
            let records = vm.get_str(obs_root.get(vm), "\0records")?;
            let records_root = vm.root_native(records);
            let mut r_len = vm.length_of_array_like(records_root.get(vm))? as usize;
            let entry_proto = vm.obs_proto(KEY_INTERSECT_ENTRY_PROTO)?;
            let entry_proto_root = vm.root_cell(entry_proto);
            let time_ms = vm.performance.now_ms();

            for ti in 0..t_len {
                vm.with_native_roots(|vm| {
                    let rec = vm.get_str(targets_root.get(vm), &ti.to_string())?;
                    if rec.cell.is_none() {
                        return Ok(());
                    }
                    let rec_root = vm.root_native(rec);
                    let h_val = vm.get_str(rec_root.get(vm), "handle")?;
                    let Some(handle) = vm
                        .primitive_string(h_val)?
                        .and_then(|s| s.parse::<u64>().ok())
                    else {
                        return Ok(());
                    };
                    let connected = vm.is_connected_to_document(handle)?;
                    let target_metrics = if connected {
                        vm.dom_host_call_raw(|h| h.layout_box_metrics(handle))
                            .unwrap_or(crate::LayoutBoxMetrics::EMPTY)
                    } else {
                        crate::LayoutBoxMetrics::EMPTY
                    };
                    let valid_boxes = connected && target_metrics.has_box && root_ok;
                    let root_bounds = if valid_boxes {
                        full_root_bounds
                    } else {
                        ClientRect::EMPTY
                    };
                    let target_rect = if valid_boxes {
                        vm.dom_host_call_raw(|h| h.bounding_client_rect(handle))
                            .unwrap_or(ClientRect::EMPTY)
                    } else {
                        ClientRect::EMPTY
                    };
                    let clip_opt = if valid_boxes {
                        vm.dom_host_call_raw(|h| h.intersection_clip_rect(root_handle, handle))
                            .unwrap_or(None)
                    } else {
                        None
                    };

                    let (is_intersecting, intersection_rect) = if let Some(inter_clip) = clip_opt {
                        let cx0 = root_bounds.x.max(inter_clip.x);
                        let cy0 = root_bounds.y.max(inter_clip.y);
                        let cx1 = (root_bounds.x + root_bounds.width)
                            .min(inter_clip.x + inter_clip.width);
                        let cy1 = (root_bounds.y + root_bounds.height)
                            .min(inter_clip.y + inter_clip.height);
                        let ix0 = target_rect.x.max(cx0);
                        let iy0 = target_rect.y.max(cy0);
                        let ix1 = (target_rect.x + target_rect.width).min(cx1);
                        let iy1 = (target_rect.y + target_rect.height).min(cy1);
                        let inter = cx1 >= cx0
                            && cy1 >= cy0
                            && ix1 >= ix0
                            && iy1 >= iy0
                            && (root_bounds.width > 0.0
                                || root_bounds.height > 0.0
                                || (target_rect.width == 0.0
                                    && target_rect.height == 0.0
                                    && ix1 == ix0
                                    && iy1 == iy0));
                        if inter {
                            (
                                true,
                                ClientRect {
                                    x: ix0,
                                    y: iy0,
                                    width: (ix1 - ix0).max(0.0),
                                    height: (iy1 - iy0).max(0.0),
                                },
                            )
                        } else {
                            (false, ClientRect::EMPTY)
                        }
                    } else {
                        (false, ClientRect::EMPTY)
                    };
                    let target_area = target_rect.width * target_rect.height;
                    let ratio = if !is_intersecting {
                        0.0
                    } else if target_area > 0.0 {
                        ((intersection_rect.width * intersection_rect.height) / target_area)
                            .clamp(0.0, 1.0)
                    } else {
                        1.0
                    };

                    let mut threshold_idx: i32 = 0;
                    if is_intersecting {
                        for (i, &t) in thresholds.iter().enumerate() {
                            if ratio >= t || (t == 0.0 && is_intersecting) {
                                threshold_idx = (i as i32) + 1;
                            }
                        }
                    }

                    let prev_idx = vm.number_property(rec_root.get(vm), "lastIdx")? as i32;
                    let value = vm.get_str(rec_root.get(vm), "lastIntersecting")?;
                    let prev_inter = vm.as_bool(value) == Some(true);
                    if prev_idx == -1 || threshold_idx != prev_idx || is_intersecting != prev_inter
                    {
                        vm.set_str(
                            rec_root.get(vm),
                            "lastIdx",
                            Val::number(f64::from(threshold_idx)),
                            true,
                        )?;
                        vm.set_str(
                            rec_root.get(vm),
                            "lastIntersecting",
                            Val::bool(is_intersecting),
                            true,
                        )?;

                        let target_obj = vm.get_str(rec_root.get(vm), "target")?;
                        let target_root = vm.root_native(target_obj);
                        let bcr_obj = vm.alloc_dom_rect(target_rect, false)?;
                        let bcr_root = vm.root_native(bcr_obj);
                        let rb_obj = vm.alloc_dom_rect(root_bounds, false)?;
                        let rb_root = vm.root_native(rb_obj);
                        let ir_obj = vm.alloc_dom_rect(intersection_rect, false)?;
                        let ir_root = vm.root_native(ir_obj);
                        let proto_now = entry_proto_root.get(vm);
                        let entry_cell = vm.alloc_with(|token| {
                            let mut c = JsCell::blank(KIND_ORDINARY);
                            c.proto = token.field(proto_now);
                            c
                        })?;
                        let entry_root = vm.root_cell(entry_cell);
                        for (k, v) in [
                            ("time", Val::number(time_ms)),
                            ("rootBounds", rb_root.get(vm)),
                            ("boundingClientRect", bcr_root.get(vm)),
                            ("intersectionRect", ir_root.get(vm)),
                            ("isIntersecting", Val::bool(is_intersecting)),
                            ("intersectionRatio", Val::number(ratio)),
                            ("target", target_root.get(vm)),
                        ] {
                            vm.def_val(
                                entry_root.get(vm),
                                &PKey::Str(k.to_owned()),
                                v,
                                false,
                                true,
                                true,
                            )?;
                        }
                        vm.set_str(
                            records_root.get(vm),
                            &r_len.to_string(),
                            Val::from_cell(entry_root.get(vm)),
                            true,
                        )?;
                        r_len += 1;
                    }
                    Ok(())
                })?;
            }
            Ok(r_len)
        })
    }

    fn deliver_intersection_observers(&mut self) -> Result<(), Fail<'gc>> {
        let cache = self.obs_cache()?;
        let list = self.get_str(cache, KEY_INTERSECT_LIST)?;
        if list.cell.is_none() {
            return Ok(());
        }
        self.with_native_roots(|vm| {
            let list_root = vm.root_native(list);
            let count = vm.length_of_array_like(list_root.get(vm))? as usize;
            if count == 0 {
                return Ok(());
            }
            let pending_obs = vm.new_array()?;
            let pending_obs_root = vm.root_native(pending_obs);
            let mut pending_len = 0usize;

            // Phase 1 (Intersection Observer §2.4 "update intersection
            // observations"): sample all observers on one shared layout
            // snapshot before invoking any user callbacks.
            for idx in 0..count {
                if vm.observer_deadline_elapsed() {
                    break;
                }
                vm.with_native_roots(|vm| {
                    let obs = vm.get_str(list_root.get(vm), &idx.to_string())?;
                    if obs.cell.is_none() {
                        return Ok(());
                    }
                    let obs_root = vm.root_native(obs);
                    let queued = vm.sample_intersection_observer(obs_root.get(vm))?;
                    if queued > 0 {
                        vm.set_str(
                            pending_obs_root.get(vm),
                            &pending_len.to_string(),
                            obs_root.get(vm),
                            true,
                        )?;
                        pending_len += 1;
                    }
                    Ok(())
                })?;
            }

            // Phase 2 (Intersection Observer §2.4 "notify intersection
            // observers"): drain queued records and invoke callbacks.
            for pi in 0..pending_len {
                if vm.observer_deadline_elapsed() {
                    break;
                }
                vm.with_native_roots(|vm| {
                    let obs = vm.get_str(pending_obs_root.get(vm), &pi.to_string())?;
                    if obs.cell.is_none() {
                        return Ok(());
                    }
                    let obs_root = vm.root_native(obs);
                    let records = vm.get_str(obs_root.get(vm), "\0records")?;
                    let records_root = vm.root_native(records);
                    if vm.length_of_array_like(records_root.get(vm))? as usize == 0 {
                        return Ok(());
                    }
                    let fresh = vm.new_array()?;
                    vm.set_str(obs_root.get(vm), "\0records", fresh, true)?;
                    let cb = vm.get_str(obs_root.get(vm), "\0cb")?;
                    let cb_root = vm.root_native(cb);
                    if vm.is_callable(cb_root.get(vm))? {
                        let obs_now = obs_root.get(vm);
                        let records_now = records_root.get(vm);
                        match vm.call_value(
                            cb_root.get(vm),
                            obs_now,
                            &[records_now, obs_now],
                            CallMode::Call,
                        ) {
                            Ok(_) => {}
                            Err(Fail::Throw(err)) => vm.record_observer_throw(err)?,
                            Err(fail) => return Err(fail),
                        }
                    }
                    Ok(())
                })?;
            }
            Ok(())
        })
    }

    fn record_observer_throw(&mut self, value: Val<'gc>) -> Result<(), Fail<'gc>> {
        if let Ok(root) = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_LAST_ERROR_ROOT)
        {
            self.set_str(Val::from_cell(root), "0", value, true)?;
        }
        Ok(())
    }
}
