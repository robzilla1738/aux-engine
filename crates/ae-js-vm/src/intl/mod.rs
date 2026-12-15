//! ECMA-402 `Intl` — the ECMAScript Internationalization API.
//!
//! Spec: ECMA-402 (ES2025 Internationalization API Specification). Locale
//! data, canonicalization, and every formatting primitive come from ICU4X
//! compiled CLDR data, as SPEC.md §14 requires. This module owns the shared
//! abstract operations of ECMA-402 §9 (locale and option negotiation) and the
//! object model glue; each service constructor lives in its own submodule.
//!
//! Object model: an Intl service object is a [`KIND_INTL`] cell whose
//! `primitive_id` is the service brand (`SVC_*`) and whose internal slots are a
//! string map (see [`Slots`]). Every Intl native function cell points at a
//! per-realm *holder* object through its `target` edge; the holder owns the
//! realm's Intl intrinsics (`%Intl.NumberFormat.prototype%`, the
//! `%SegmentsPrototype%`, the fallback symbol, …) so that natives resolve
//! intrinsics of their own realm without consulting mutable globals.

use std::collections::BTreeMap;

use ae_gc::{Gc, GcError, GcScope};
use icu_locale::{LanguageIdentifier, Locale};
use icu_provider::prelude::*;

use crate::cell::{JsCell, KIND_INTL, KIND_ORDINARY, Key};
use crate::exec::{Fail, Interp, PKey, PropertyDesc, Val, fail_gc};
use crate::native::{self, SYM_TO_STRING_TAG};

mod cldr49;
mod collator;
pub(crate) mod datetime;
mod digits;
mod display;
mod duration;
mod list;
mod locale;
mod number;
mod plural;
mod relative;
mod segmenter;
pub(crate) mod tag;

/// First native id owned by the Intl subsystem.
pub(crate) const N_INTL_BASE: u32 = 20_000;
/// One past the last native id owned by the Intl subsystem.
pub(crate) const N_INTL_END: u32 = 22_000;

const N_GET_CANONICAL_LOCALES: u32 = N_INTL_BASE;
const N_SUPPORTED_VALUES_OF: u32 = N_INTL_BASE + 1;

pub(crate) const N_LOCALE_BASE: u32 = N_INTL_BASE + 100;

/// Service brand of `Intl.Locale` instances.
pub(crate) const SVC_LOCALE: u32 = 1;

/// Internal slots of an Intl service object, as a string map.
pub(crate) type Slots = BTreeMap<String, String>;

/// Whether `id` is dispatched by [`call`].
pub(crate) fn owns(id: u32) -> bool {
    (N_INTL_BASE..N_INTL_END).contains(&id)
}

/// One native invocation's receiver, arguments, and construct state.
pub(crate) struct Call<'a, 'gc> {
    pub(crate) callee: Val<'gc>,
    pub(crate) this: Val<'gc>,
    pub(crate) args: &'a [Val<'gc>],
    pub(crate) new_target: Val<'gc>,
    pub(crate) construct: bool,
}

impl<'gc> Call<'_, 'gc> {
    pub(crate) fn arg(&self, index: usize) -> Val<'gc> {
        self.args.get(index).copied().unwrap_or_else(Val::undef)
    }
}

/// Dispatches an Intl native.
pub(crate) fn call<'gc>(
    vm: &mut Interp<'gc>,
    id: u32,
    c: &Call<'_, 'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    match id {
        N_GET_CANONICAL_LOCALES => {
            // Spec: ECMA-402 §8.3.1 Intl.getCanonicalLocales.
            let list = canonicalize_locale_list(vm, c.arg(0))?;
            array_from_strings(vm, &list)
        }
        N_SUPPORTED_VALUES_OF => supported_values_of(vm, c.arg(0)),
        _ if (N_LOCALE_BASE..N_LOCALE_BASE + 100).contains(&id) => locale::call(vm, id, c),
        _ if (N_INTL_BASE + 200..number::N_END).contains(&id) => number::call(vm, id, c),
        _ if (N_INTL_BASE + 300..plural::N_END).contains(&id) => plural::call(vm, id, c),
        _ if (N_INTL_BASE + 400..collator::N_END).contains(&id) => collator::call(vm, id, c),
        _ if (N_INTL_BASE + 500..list::N_END).contains(&id) => list::call(vm, id, c),
        _ if (N_INTL_BASE + 600..segmenter::N_END).contains(&id) => segmenter::call(vm, id, c),
        _ if (N_INTL_BASE + 700..relative::N_END).contains(&id) => relative::call(vm, id, c),
        _ if (N_INTL_BASE + 800..display::N_END).contains(&id) => display::call(vm, id, c),
        _ if (N_INTL_BASE + 900..datetime::N_END).contains(&id) => datetime::call(vm, id, c),
        _ if (N_INTL_BASE + 1000..duration::N_END).contains(&id) => duration::call(vm, id, c),
        _ => Err(crate::exec::host(format!("unknown Intl native {id}"))),
    }
}

// ---------------------------------------------------------------------------
// Bootstrap
// ---------------------------------------------------------------------------

/// Bootstrap-time builder for Intl intrinsics.
pub(crate) struct Boot<'a, 'gc> {
    pub(crate) scope: &'a mut GcScope<'gc>,
    pub(crate) object_proto: Gc<'gc, JsCell>,
    pub(crate) function_proto: Gc<'gc, JsCell>,
    pub(crate) string_proto: Gc<'gc, JsCell>,
    pub(crate) iterator_proto: Gc<'gc, JsCell>,
    pub(crate) holder: Gc<'gc, JsCell>,
}

impl<'gc> Boot<'_, 'gc> {
    /// Allocates an ordinary object inheriting from `proto`.
    pub(crate) fn object(&mut self, proto: Gc<'gc, JsCell>) -> Result<Gc<'gc, JsCell>, GcError> {
        self.scope.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_ORDINARY);
            cell.proto = token.field(proto);
            cell
        })
    }

    /// Allocates a native function whose `target` edge is the realm holder.
    pub(crate) fn function(
        &mut self,
        name: &str,
        length: u32,
        id: u32,
        constructable: bool,
    ) -> Result<Gc<'gc, JsCell>, GcError> {
        let func = native::make_fn(
            self.scope,
            name,
            length,
            id,
            self.function_proto,
            constructable,
        )?;
        native::def_str(
            self.scope,
            func,
            self.string_proto,
            "name",
            name,
            false,
            false,
            true,
        )?;
        let holder = self.holder;
        self.scope.mutate_cell(func, |cell, token| {
            cell.target = token.field(holder);
        })?;
        Ok(func)
    }

    /// Defines a writable, non-enumerable, configurable builtin method.
    pub(crate) fn method(
        &mut self,
        obj: Gc<'gc, JsCell>,
        name: &str,
        length: u32,
        id: u32,
    ) -> Result<(), GcError> {
        let func = self.function(name, length, id, false)?;
        native::def_gc(self.scope, obj, name, func, true, false, true)
    }

    /// Defines a configurable accessor with a getter only.
    pub(crate) fn getter(
        &mut self,
        obj: Gc<'gc, JsCell>,
        name: &str,
        id: u32,
    ) -> Result<(), GcError> {
        let func = self.function(&format!("get {name}"), 0, id, false)?;
        native::def_accessor_pair(self.scope, obj, name, Some(func), None)
    }

    /// Defines the `@@toStringTag` data property (non-writable, configurable).
    pub(crate) fn tag(&mut self, obj: Gc<'gc, JsCell>, text: &str) -> Result<(), GcError> {
        let string_proto = self.string_proto;
        let value = self.scope.alloc_with(|token| {
            let mut cell = JsCell::blank(crate::cell::KIND_STRING);
            cell.extensible = false;
            text.clone_into(&mut cell.text);
            cell.proto = token.field(string_proto);
            cell
        })?;
        native::def_gc_key(
            self.scope,
            obj,
            Key::Sym(SYM_TO_STRING_TAG),
            value,
            false,
            false,
            true,
        )
    }

    /// Creates a service constructor and its prototype object, installs the
    /// `prototype`/`constructor` links, registers both on the holder, and
    /// defines the constructor on `%Intl%`.
    pub(crate) fn service(
        &mut self,
        intl: Gc<'gc, JsCell>,
        name: &str,
        length: u32,
        id: u32,
    ) -> Result<(Gc<'gc, JsCell>, Gc<'gc, JsCell>), GcError> {
        let proto = self.object(self.object_proto)?;
        let ctor = self.function(name, length, id, true)?;
        native::def_gc(self.scope, ctor, "prototype", proto, false, false, false)?;
        native::def_gc(self.scope, proto, "constructor", ctor, true, false, true)?;
        native::def_gc(self.scope, intl, name, ctor, true, false, true)?;
        native::def_gc(
            self.scope,
            self.holder,
            &format!("{name}.prototype"),
            proto,
            true,
            false,
            true,
        )?;
        native::def_gc(self.scope, self.holder, name, ctor, true, false, true)?;
        Ok((ctor, proto))
    }
}

/// Installs `%Intl%` and every service constructor, returning the `Intl`
/// namespace object for the global binding.
///
/// Spec: ECMA-402 §8 (The Intl Object).
pub(crate) fn install<'gc>(
    scope: &mut GcScope<'gc>,
    object_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    iterator_proto: Gc<'gc, JsCell>,
) -> Result<Gc<'gc, JsCell>, GcError> {
    let holder = scope.alloc_with(|_| JsCell::blank(KIND_ORDINARY))?;
    let mut boot = Boot {
        scope,
        object_proto,
        function_proto,
        string_proto,
        iterator_proto,
        holder,
    };
    native::def_gc(
        boot.scope,
        holder,
        FUNCTION_PROTO,
        function_proto,
        true,
        false,
        true,
    )?;
    let intl = boot.object(object_proto)?;
    boot.tag(intl, "Intl")?;
    boot.method(intl, "getCanonicalLocales", 1, N_GET_CANONICAL_LOCALES)?;
    boot.method(intl, "supportedValuesOf", 1, N_SUPPORTED_VALUES_OF)?;
    locale::install(&mut boot, intl)?;
    number::install(&mut boot, intl)?;
    plural::install(&mut boot, intl)?;
    collator::install(&mut boot, intl)?;
    list::install(&mut boot, intl)?;
    segmenter::install(&mut boot, intl)?;
    relative::install(&mut boot, intl)?;
    display::install(&mut boot, intl)?;
    datetime::install(&mut boot, intl)?;
    duration::install(&mut boot, intl)?;
    Ok(intl)
}

// ---------------------------------------------------------------------------
// Locale-sensitive ECMA-262 built-ins (ECMA-402 §17–§20)

/// Spec: ECMA-402 §18.2.1 Number.prototype.toLocaleString and §19.1.1
/// BigInt.prototype.toLocaleString — `value` is the receiver's primitive.
pub(crate) fn number_to_locale_string<'gc>(
    vm: &mut Interp<'gc>,
    value: Val<'gc>,
    locales: Val<'gc>,
    options: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let slots = number::initialize(vm, locales, options)?;
    let numeric = number::to_intl_mathematical_value(vm, value)?;
    vm.new_string(&parts_text(
        &number::Formatter::new(&slots).format(&numeric),
    ))
}

/// Spec: ECMA-402 §17.1.2.1 TransformCase. Only Azeri, Lithuanian and
/// Turkish carry language-sensitive mappings in Unicode `SpecialCasing`;
/// every other locale uses the root mappings.
pub(crate) fn transform_case<'gc>(
    vm: &mut Interp<'gc>,
    text: &str,
    locales: Val<'gc>,
    upper: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    let requested = canonicalize_locale_list(vm, locales)?;
    let tag = requested.first().map_or(DEFAULT_LOCALE, String::as_str);
    let language = tag
        .parse::<Locale>()
        .ok()
        .map(|locale| locale.id.language)
        .filter(|language| matches!(language.as_str(), "az" | "lt" | "tr"))
        .map_or(LanguageIdentifier::UNKNOWN, LanguageIdentifier::from);
    let mapper = icu_casemap::CaseMapper::new();
    let mapped = if upper {
        mapper.uppercase_to_string(text, &language)
    } else {
        mapper.lowercase_to_string(text, &language)
    };
    vm.new_string(&mapped)
}

/// Spec: ECMA-402 §17.1.1 String.prototype.localeCompare.
pub(crate) fn locale_compare<'gc>(
    vm: &mut Interp<'gc>,
    left: &str,
    right: &str,
    locales: Val<'gc>,
    options: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let slots = collator::initialize(vm, locales, options)?;
    collator::compare(&slots, left, right)
        .map(Val::number)
        .map_err(crate::exec::host)
}

// ---------------------------------------------------------------------------
// Object model helpers

/// Holder key of `%Function.prototype%`, for functions created at run time.
const FUNCTION_PROTO: &str = "%Function.prototype%";
/// Holder key of the legacy-constructor fallback symbol (ECMA-402 §8.1.x
/// `%Intl%.[[FallbackSymbol]]`).
const FALLBACK_SYMBOL: &str = "%FallbackSymbol%";

/// One element of a formatted-parts list (ECMA-402 "Parts Record").
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FPart {
    pub(crate) kind: &'static str,
    pub(crate) text: String,
    pub(crate) source: Option<&'static str>,
    /// The `unit` field of a part, when it differs per part
    /// (DurationFormat).
    pub(crate) unit: Option<&'static str>,
}

impl FPart {
    pub(crate) fn new(kind: &'static str, text: impl Into<String>) -> Self {
        Self {
            kind,
            text: text.into(),
            source: None,
            unit: None,
        }
    }
}

/// Concatenates the values of a parts list.
pub(crate) fn parts_text(parts: &[FPart]) -> String {
    parts.iter().map(|part| part.text.as_str()).collect()
}

/// Builds the Array of `{ type, value [, source] [, unit] }` objects that
/// every `formatToParts` returns. `unit` is attached to all non-literal
/// parts when given (RelativeTimeFormat).
pub(crate) fn parts_array<'gc>(
    vm: &mut Interp<'gc>,
    parts: &[FPart],
    unit: Option<&str>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let array = vm.new_array()?;
    for (index, part) in parts.iter().enumerate() {
        let object = vm.new_object()?;
        set_string(vm, object, "type", part.kind)?;
        set_string(vm, object, "value", &part.text)?;
        if let Some(unit) = part.unit.or(unit)
            && (part.kind != "literal" || part.unit.is_some())
        {
            set_string(vm, object, "unit", unit)?;
        }
        if let Some(source) = part.source {
            set_string(vm, object, "source", source)?;
        }
        vm.create_data_index(array, index as u32, object)?;
    }
    Ok(array)
}

/// A `fmt::Write` sink that records the byte span of every ICU4X part.
struct PartSink {
    text: String,
    spans: Vec<(usize, usize, &'static str)>,
}

impl std::fmt::Write for PartSink {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        self.text.push_str(s);
        Ok(())
    }
}

impl writeable::PartsWrite for PartSink {
    type SubPartsWrite = Self;

    fn with_part(
        &mut self,
        part: writeable::Part,
        mut f: impl FnMut(&mut Self::SubPartsWrite) -> std::fmt::Result,
    ) -> std::fmt::Result {
        let start = self.text.len();
        f(self)?;
        self.spans.push((start, self.text.len(), part.value));
        Ok(())
    }
}

/// Renders an ICU4X `Writeable`, returning its text and annotated spans
/// `(start, end, part name)` in completion order.
pub(crate) fn write_parts(
    value: &impl writeable::Writeable,
) -> (String, Vec<(usize, usize, &'static str)>) {
    let mut sink = PartSink {
        text: String::new(),
        spans: Vec::new(),
    };
    // Writing into a String cannot fail; a formatter error leaves the text
    // produced so far.
    let _ = value.write_to_parts(&mut sink);
    (sink.text, sink.spans)
}

/// Creates an anonymous built-in function that captures `captured` in its
/// `home` edge (bound `format`/`compare` functions, ECMA-402 §16.5.2).
pub(crate) fn bound_function<'gc>(
    vm: &mut Interp<'gc>,
    callee: Val<'gc>,
    id: u32,
    length: u32,
    captured: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let holder_val = holder(vm, callee)?;
    let function_proto = vm.get_str(holder_val, FUNCTION_PROTO)?;
    let (Some(holder_cell), Some(proto_cell), Some(captured_cell)) =
        (holder_val.cell(), function_proto.cell(), captured.cell())
    else {
        return Err(crate::exec::host(
            "Intl bound function is missing an intrinsic",
        ));
    };
    let cell = vm.alloc_with(|token| {
        let mut cell = JsCell::blank(crate::cell::KIND_FUNCTION);
        cell.proto = token.field(proto_cell);
        cell.native_id = id;
        cell.length = f64::from(length);
        cell.target = token.field(holder_cell);
        cell.home = token.field(captured_cell);
        cell
    })?;
    let function = Val::from_cell(cell);
    for (name, value) in [
        ("length", Val::number(f64::from(length))),
        ("name", vm.new_string("")?),
    ] {
        vm.define_own_property(
            function,
            &PKey::Str(name.to_owned()),
            PropertyDesc {
                value: Some(value),
                writable: Some(false),
                getter: None,
                setter: None,
                enumerable: Some(false),
                configurable: Some(true),
            },
        )?;
    }
    Ok(function)
}

/// The object captured by a [`bound_function`], or cached on a service
/// object, in the `home` edge.
pub(crate) fn home_of<'gc>(
    vm: &mut Interp<'gc>,
    value: Val<'gc>,
) -> Result<Option<Val<'gc>>, Fail<'gc>> {
    let Some(cell) = value.cell() else {
        return Ok(None);
    };
    Ok(vm
        .scope
        .read_field(cell, |c| &c.home)
        .map_err(fail_gc)?
        .map(Val::from_cell))
}

/// Stores `target` in the `home` edge of `object`.
pub(crate) fn set_home<'gc>(
    vm: &mut Interp<'gc>,
    object: Val<'gc>,
    target: Val<'gc>,
) -> Result<(), Fail<'gc>> {
    let (Some(cell), Some(target_cell)) = (object.cell(), target.cell()) else {
        return Err(crate::exec::host("Intl home edge requires objects"));
    };
    vm.scope
        .mutate_cell(cell, |c, token| {
            c.home = token.field(target_cell);
        })
        .map_err(fail_gc)
}

/// `%Intl%.[[FallbackSymbol]]` of the callee's realm, created on first use.
fn fallback_symbol<'gc>(vm: &mut Interp<'gc>, callee: Val<'gc>) -> Result<PKey, Fail<'gc>> {
    let holder_val = holder(vm, callee)?;
    let mut symbol = vm.get_str(holder_val, FALLBACK_SYMBOL)?;
    if vm.symbol_id(symbol).is_none() {
        symbol = vm.new_symbol(Some("IntlLegacyConstructedSymbol".to_owned()));
        define_hidden(
            vm,
            holder_val,
            PKey::Str(FALLBACK_SYMBOL.to_owned()),
            symbol,
        )?;
    }
    match vm.symbol_id(symbol) {
        Some(id) => Ok(PKey::Sym(id)),
        None => Err(crate::exec::host("Intl fallback symbol allocation failed")),
    }
}

/// Spec: ECMA-402 §16.1.1 step 5 ChainNumberFormat / §11.1.1 step 4
/// ChainDateTimeFormat (normative optional legacy constructor behaviour).
pub(crate) fn chain_legacy<'gc>(
    vm: &mut Interp<'gc>,
    c: &Call<'_, 'gc>,
    name: &str,
    instance: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    if c.construct || !vm.is_object(c.this)? {
        return Ok(instance);
    }
    let ctor = intrinsic(vm, c.callee, name)?;
    if !vm.ordinary_has_instance(ctor, c.this)? {
        return Ok(instance);
    }
    let key = fallback_symbol(vm, c.callee)?;
    let defined = vm.define_own_property(
        c.this,
        &key,
        PropertyDesc {
            value: Some(instance),
            writable: Some(false),
            getter: None,
            setter: None,
            enumerable: Some(false),
            configurable: Some(false),
        },
    )?;
    if !defined {
        return Err(vm.type_error("cannot define the Intl legacy constructor slot"));
    }
    Ok(c.this)
}

/// Spec: ECMA-402 §16.5.x UnwrapNumberFormat / §11.5.x UnwrapDateTimeFormat.
pub(crate) fn unwrap_legacy<'gc>(
    vm: &mut Interp<'gc>,
    c: &Call<'_, 'gc>,
    service: u32,
    name: &str,
    what: &str,
) -> Result<(Val<'gc>, Slots), Fail<'gc>> {
    if let Some(slots) = slots_of(vm, c.this, service)? {
        return Ok((c.this, slots));
    }
    if vm.is_object(c.this)? {
        let ctor = intrinsic(vm, c.callee, name)?;
        if vm.ordinary_has_instance(ctor, c.this)? {
            let key = fallback_symbol(vm, c.callee)?;
            let inner = vm.get(c.this, key, c.this)?;
            if let Some(slots) = slots_of(vm, inner, service)? {
                return Ok((inner, slots));
            }
        }
    }
    Err(vm.type_error(&format!("{what} called on an incompatible receiver")))
}
// ---------------------------------------------------------------------------

/// The realm holder reachable from an Intl native function.
pub(crate) fn holder<'gc>(vm: &mut Interp<'gc>, callee: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    let Some(cell) = callee.cell() else {
        return Err(crate::exec::host("Intl native without a callee"));
    };
    vm.scope
        .read_field(cell, |c| &c.target)
        .map_err(fail_gc)?
        .map(Val::from_cell)
        .ok_or_else(|| crate::exec::host("Intl native without a realm holder"))
}

/// Reads the intrinsic `name` from the holder of `callee`'s realm.
pub(crate) fn intrinsic<'gc>(
    vm: &mut Interp<'gc>,
    callee: Val<'gc>,
    name: &str,
) -> Result<Val<'gc>, Fail<'gc>> {
    let holder = holder(vm, callee)?;
    vm.get_str(holder, name)
}

/// Spec: ECMA-262 §10.1.13 OrdinaryCreateFromConstructor, specialised for the
/// Intl service `name`. The prototype is resolved before any option is read,
/// so user-observable `prototype` lookups keep their specified order.
pub(crate) fn create_instance<'gc>(
    vm: &mut Interp<'gc>,
    c: &Call<'_, 'gc>,
    service: u32,
    name: &str,
) -> Result<Val<'gc>, Fail<'gc>> {
    let mut proto = Val::undef();
    if c.construct && vm.is_object(c.new_target)? {
        proto = vm.get_str(c.new_target, "prototype")?;
        if !vm.is_object(proto)? {
            // GetFunctionRealm: fall back to the intrinsic of the realm that
            // owns newTarget (ECMA-262 §10.1.14 step 4).
            proto = Val::undef();
            if let Some(target) = c.new_target.cell()
                && let Some(global) = vm
                    .scope
                    .read_field(target, |cell| &cell.realm)
                    .map_err(fail_gc)?
                && global != vm.global
            {
                let namespace = vm.get_str(Val::from_cell(global), "Intl")?;
                if vm.is_object(namespace)? {
                    let ctor = vm.get_str(namespace, name)?;
                    if vm.is_object(ctor)? {
                        let candidate = vm.get_str(ctor, "prototype")?;
                        if vm.is_object(candidate)? {
                            proto = candidate;
                        }
                    }
                }
            }
        }
    }
    if !vm.is_object(proto)? {
        proto = intrinsic(vm, c.callee, &format!("{name}.prototype"))?;
    }
    let Some(proto_cell) = proto.cell() else {
        return Err(crate::exec::host("Intl prototype intrinsic is missing"));
    };
    let cell = vm.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_INTL);
        cell.proto = token.field(proto_cell);
        cell.primitive_id = service;
        cell
    })?;
    Ok(Val::from_cell(cell))
}

/// Stores the internal slots of an Intl object.
pub(crate) fn set_slots<'gc>(
    vm: &mut Interp<'gc>,
    obj: Val<'gc>,
    slots: &Slots,
) -> Result<(), Fail<'gc>> {
    let Some(cell) = obj.cell() else {
        return Err(crate::exec::host("Intl slots on a non-object"));
    };
    let flat: Vec<String> = slots
        .iter()
        .flat_map(|(k, v)| [k.clone(), v.clone()])
        .collect();
    vm.scope
        .mutate_cell(cell, |cell, _| {
            cell.extra_mut().keys = flat;
            cell.iter_done = true;
        })
        .map_err(fail_gc)
}

/// Reads the internal slots of `value` when it is an initialized Intl object
/// of brand `service`.
pub(crate) fn slots_of<'gc>(
    vm: &mut Interp<'gc>,
    value: Val<'gc>,
    service: u32,
) -> Result<Option<Slots>, Fail<'gc>> {
    let Some(cell) = value.cell() else {
        return Ok(None);
    };
    let cell_ref = vm.scope.get(cell).map_err(fail_gc)?;
    if cell_ref.kind != KIND_INTL || cell_ref.primitive_id != service || !cell_ref.iter_done {
        return Ok(None);
    }
    let mut slots = Slots::new();
    for pair in cell_ref.keys_slice().as_chunks::<2>().0 {
        slots.insert(pair[0].clone(), pair[1].clone());
    }
    Ok(Some(slots))
}

/// Brand check: the slots of `value`, or a TypeError naming `method`.
pub(crate) fn require_slots<'gc>(
    vm: &mut Interp<'gc>,
    value: Val<'gc>,
    service: u32,
    method: &str,
) -> Result<Slots, Fail<'gc>> {
    match slots_of(vm, value, service)? {
        Some(slots) => Ok(slots),
        None => Err(vm.type_error(&format!("{method} called on an incompatible receiver"))),
    }
}

/// A slot value, or the empty string when absent.
pub(crate) fn slot<'a>(slots: &'a Slots, name: &str) -> &'a str {
    slots.get(name).map_or("", String::as_str)
}

/// Creates an Array of string values.
pub(crate) fn array_from_strings<'gc>(
    vm: &mut Interp<'gc>,
    items: &[String],
) -> Result<Val<'gc>, Fail<'gc>> {
    let array = vm.new_array()?;
    for (index, item) in items.iter().enumerate() {
        let value = vm.new_string(item)?;
        vm.create_data_index(array, index as u32, value)?;
    }
    Ok(array)
}

/// Defines an own enumerable data property holding a string.
pub(crate) fn set_string<'gc>(
    vm: &mut Interp<'gc>,
    obj: Val<'gc>,
    name: &str,
    text: &str,
) -> Result<(), Fail<'gc>> {
    let value = vm.new_string(text)?;
    vm.create_data_str(obj, name, value)
}

/// Defines a non-enumerable, writable, configurable data property.
pub(crate) fn define_hidden<'gc>(
    vm: &mut Interp<'gc>,
    obj: Val<'gc>,
    key: PKey,
    value: Val<'gc>,
) -> Result<(), Fail<'gc>> {
    vm.define_own_property(
        obj,
        &key,
        PropertyDesc {
            value: Some(value),
            writable: Some(true),
            getter: None,
            setter: None,
            enumerable: Some(false),
            configurable: Some(true),
        },
    )?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Locale availability (ECMA-402 §9.1 internal slots of service constructors)
// ---------------------------------------------------------------------------

/// Spec: ECMA-402 §6.2.3 DefaultLocale. The engine has no host locale
/// negotiation; the default is the canonical, always-available `en-US`.
pub(crate) const DEFAULT_LOCALE: &str = "en-US";

/// Whether CLDR locale data for `id` is shipped, i.e. whether `id` is a member
/// of `[[AvailableLocales]]`.
///
/// ICU4X compiled data is deduplicated along the CLDR inheritance chain, so
/// membership is decided by whether the locale's own display-name data
/// resolves along its fallback chain without reaching the root locale.
/// Variant subtags never name a data locale.
pub(crate) fn is_available(id: &LanguageIdentifier) -> bool {
    if !id.variants.is_empty() || id.language.is_unknown() {
        return false;
    }
    // Languages whose CLDR data the bundled supplement provides (ICU4X 2.4
    // omits their plural rules from its compiled data, so its display-name
    // probe below would otherwise reject them).
    if cldr49::has_language(id.language.as_str()) {
        return true;
    }
    let data_locale = DataLocale::from(id);
    DataProvider::<icu_experimental::displaynames::provider::LocaleNamesLanguageV0>::load(
        &icu_experimental::provider::Baked,
        DataRequest {
            id: DataIdentifierBorrowed::for_locale(&data_locale),
            metadata: {
                let mut metadata = DataRequestMetadata::default();
                metadata.silent = true;
                metadata
            },
        },
    )
    .is_ok()
}

/// Spec: ECMA-402 §9.2.2 BestAvailableLocale.
pub(crate) fn best_available(candidate: &str) -> Option<String> {
    let mut candidate = candidate.to_owned();
    loop {
        if let Ok(id) = candidate.parse::<LanguageIdentifier>()
            && is_available(&id)
        {
            return Some(candidate);
        }
        let mut pos = candidate.rfind('-')?;
        if pos >= 2 && candidate.as_bytes()[pos - 2] == b'-' {
            pos -= 2;
        }
        candidate.truncate(pos);
    }
}

/// A requested locale with its Unicode extension sequence removed.
fn without_unicode_extension(locale: &Locale) -> String {
    let mut stripped = locale.clone();
    stripped.extensions.unicode.clear();
    stripped.to_string()
}

/// Result of [`lookup_matcher`].
pub(crate) struct Matched {
    /// The available locale.
    pub(crate) locale: String,
    /// The requested locale that produced the match (carries `-u-` data).
    pub(crate) requested: Option<Locale>,
}

/// Spec: ECMA-402 §9.2.3 LookupMatcher. `BestFitMatcher` (§9.2.4) is
/// implementation-defined and uses the same algorithm.
pub(crate) fn lookup_matcher(requested: &[String]) -> Matched {
    for tag in requested {
        let Ok(locale) = tag.parse::<Locale>() else {
            continue;
        };
        if let Some(available) = best_available(&without_unicode_extension(&locale)) {
            return Matched {
                locale: available,
                requested: Some(locale),
            };
        }
    }
    Matched {
        locale: DEFAULT_LOCALE.to_owned(),
        requested: None,
    }
}

/// Result of [`resolve_locale`].
pub(crate) struct Resolved {
    /// `[[locale]]` — the available locale plus supported `-u-` keywords.
    pub(crate) locale: String,
    /// `[[dataLocale]]` — the available locale without extensions.
    pub(crate) data_locale: String,
    /// Resolved value per relevant extension key; `None` is the spec's null.
    pub(crate) values: BTreeMap<&'static str, Option<String>>,
}

impl Resolved {
    /// The resolved value of `key`, if not null.
    pub(crate) fn value(&self, key: &str) -> Option<&str> {
        self.values.get(key).and_then(|v| v.as_deref())
    }
}

/// Spec: ECMA-402 §9.2.6 ResolveLocale.
///
/// `options` carries the per-key option overrides (`Some(None)` is an explicit
/// null). `data(key, locale)` returns `localeData[locale][key]`, default first.
pub(crate) fn resolve_locale(
    requested: &[String],
    options: &[(&'static str, Option<String>)],
    relevant_keys: &[&'static str],
    data: &dyn Fn(&str, &str) -> Vec<Option<String>>,
) -> Resolved {
    let matched = lookup_matcher(requested);
    let found = matched.locale;
    let mut values = BTreeMap::new();
    let mut supported: Vec<(&'static str, String)> = Vec::new();
    for key in relevant_keys {
        let key_data = data(key, &found);
        let mut value: Option<String> = key_data.first().cloned().flatten();
        let mut supported_keyword: Option<String> = None;
        let requested_value = matched
            .requested
            .as_ref()
            .and_then(|locale| tag::parse_key(key).and_then(|k| tag::keyword(locale, k)));
        if let Some(requested_value) = requested_value {
            if !requested_value.is_empty() {
                if key_data.contains(&Some(requested_value.clone())) {
                    value = Some(requested_value.clone());
                    supported_keyword = Some(requested_value);
                }
            } else if key_data.contains(&Some("true".to_owned())) {
                value = Some("true".to_owned());
                supported_keyword = Some(String::new());
            }
        }
        if let Some((_, option)) = options.iter().find(|(k, _)| k == key) {
            let mut option_value = option.clone();
            if let Some(text) = &option_value {
                let canonical = tag::canonical_keyword_value(key, &text.to_ascii_lowercase());
                option_value = Some(if canonical.is_empty() {
                    "true".to_owned()
                } else {
                    canonical
                });
            }
            if option_value != value && key_data.contains(&option_value) {
                value = option_value;
                supported_keyword = None;
            }
        }
        if let Some(keyword) = supported_keyword {
            supported.push((key, keyword));
        }
        values.insert(*key, value);
    }
    let mut locale = found.clone();
    if !supported.is_empty()
        && let Ok(mut parsed) = found.parse::<Locale>()
    {
        for (key, value) in &supported {
            if let Some(k) = tag::parse_key(key) {
                tag::set_keyword(
                    &mut parsed,
                    k,
                    Some(if value.is_empty() { "true" } else { value }),
                );
            }
        }
        locale = parsed.to_string();
    }
    Resolved {
        locale,
        data_locale: found,
        values,
    }
}

// ---------------------------------------------------------------------------
// Shared abstract operations (ECMA-402 §9.2)
// ---------------------------------------------------------------------------

/// Spec: ECMA-402 §9.2.1 CanonicalizeLocaleList.
pub(crate) fn canonicalize_locale_list<'gc>(
    vm: &mut Interp<'gc>,
    locales: Val<'gc>,
) -> Result<Vec<String>, Fail<'gc>> {
    let mut seen: Vec<String> = Vec::new();
    if vm.is_undefined(locales) {
        return Ok(seen);
    }
    if vm.is_string(locales)? || slots_of(vm, locales, SVC_LOCALE)?.is_some() {
        let tag = locale_list_element(vm, locales)?;
        seen.push(tag);
        return Ok(seen);
    }
    let object = vm.to_object(locales)?;
    // ToLength(? Get(O, "length")) — ECMA-262 §7.1.20.
    let length_value = vm.get_str(object, "length")?;
    let length = vm.to_number(length_value)?;
    let length = if length.is_nan() || length <= 0.0 {
        0.0
    } else {
        length.floor().min(9_007_199_254_740_991.0)
    };
    let mut k = 0.0f64;
    while k < length {
        let key = if k < 4_294_967_295.0 {
            PKey::Index(k as u32)
        } else {
            PKey::Str(format!("{k}"))
        };
        if vm.has(object, &key)? {
            let value = vm.get(object, key, object)?;
            let tag = locale_list_element(vm, value)?;
            if !seen.contains(&tag) {
                seen.push(tag);
            }
        }
        k += 1.0;
    }
    Ok(seen)
}

/// Steps 7.c.ii–vii of CanonicalizeLocaleList for one element.
fn locale_list_element<'gc>(vm: &mut Interp<'gc>, value: Val<'gc>) -> Result<String, Fail<'gc>> {
    if !vm.is_string(value)? && !vm.is_object(value)? {
        return Err(vm.type_error("locale list element must be a string or an object"));
    }
    if let Some(slots) = slots_of(vm, value, SVC_LOCALE)? {
        return Ok(slot(&slots, "locale").to_owned());
    }
    let text = vm.to_string(value)?;
    match tag::canonicalize(&text) {
        Some(locale) => Ok(locale.text),
        None => Err(vm.range_error(&format!("invalid language tag: {text}"))),
    }
}

/// Spec: ECMA-402 §9.2.11 GetOptionsObject. `None` stands for the fresh
/// null-prototype object, whose every property reads as undefined.
pub(crate) fn get_options_object<'gc>(
    vm: &mut Interp<'gc>,
    options: Val<'gc>,
) -> Result<Option<Val<'gc>>, Fail<'gc>> {
    if vm.is_undefined(options) {
        return Ok(None);
    }
    if vm.is_object(options)? {
        return Ok(Some(options));
    }
    Err(vm.type_error("options must be an object or undefined"))
}

/// Spec: ECMA-402 §9.2.10 CoerceOptionsToObject.
pub(crate) fn coerce_options_to_object<'gc>(
    vm: &mut Interp<'gc>,
    options: Val<'gc>,
) -> Result<Option<Val<'gc>>, Fail<'gc>> {
    if vm.is_undefined(options) {
        return Ok(None);
    }
    vm.to_object(options).map(Some)
}

/// Reads `options[property]`, or undefined for the empty options object.
pub(crate) fn option_value<'gc>(
    vm: &mut Interp<'gc>,
    options: Option<Val<'gc>>,
    property: &str,
) -> Result<Val<'gc>, Fail<'gc>> {
    match options {
        Some(object) => vm.get_str(object, property),
        None => Ok(Val::undef()),
    }
}

/// Spec: ECMA-402 §9.2.12 GetOption with type string. An empty `allowed`
/// slice accepts every value.
pub(crate) fn get_string_option<'gc>(
    vm: &mut Interp<'gc>,
    options: Option<Val<'gc>>,
    property: &str,
    allowed: &[&str],
) -> Result<Option<String>, Fail<'gc>> {
    let value = option_value(vm, options, property)?;
    if vm.is_undefined(value) {
        return Ok(None);
    }
    let text = vm.to_string(value)?;
    if !allowed.is_empty() && !allowed.contains(&text.as_str()) {
        return Err(vm.range_error(&format!("invalid value \"{text}\" for option {property}")));
    }
    Ok(Some(text))
}

/// Spec: ECMA-402 §9.2.12 GetOption with type boolean.
pub(crate) fn get_bool_option<'gc>(
    vm: &mut Interp<'gc>,
    options: Option<Val<'gc>>,
    property: &str,
) -> Result<Option<bool>, Fail<'gc>> {
    let value = option_value(vm, options, property)?;
    if vm.is_undefined(value) {
        return Ok(None);
    }
    vm.to_boolean(value).map(Some)
}

/// Spec: ECMA-402 §9.2.14 DefaultNumberOption.
pub(crate) fn default_number_option<'gc>(
    vm: &mut Interp<'gc>,
    value: Val<'gc>,
    minimum: f64,
    maximum: f64,
    fallback: Option<f64>,
) -> Result<Option<f64>, Fail<'gc>> {
    if vm.is_undefined(value) {
        return Ok(fallback);
    }
    let number = vm.to_number(value)?;
    if number.is_nan() || number < minimum || number > maximum {
        return Err(vm.range_error("numeric option is out of range"));
    }
    Ok(Some(number.floor()))
}

/// Spec: ECMA-402 §9.2.15 GetNumberOption.
pub(crate) fn get_number_option<'gc>(
    vm: &mut Interp<'gc>,
    options: Option<Val<'gc>>,
    property: &str,
    minimum: f64,
    maximum: f64,
    fallback: Option<f64>,
) -> Result<Option<f64>, Fail<'gc>> {
    let value = option_value(vm, options, property)?;
    default_number_option(vm, value, minimum, maximum, fallback)
}

/// Reads and validates the `localeMatcher` option shared by every service.
pub(crate) fn get_locale_matcher<'gc>(
    vm: &mut Interp<'gc>,
    options: Option<Val<'gc>>,
) -> Result<(), Fail<'gc>> {
    get_string_option(vm, options, "localeMatcher", &["lookup", "best fit"]).map(|_| ())
}

/// Spec: ECMA-402 §9.2.9 FilterLocales with §9.2.8 LookupSupportedLocales,
/// as used by every `supportedLocalesOf`.
pub(crate) fn supported_locales_of<'gc>(
    vm: &mut Interp<'gc>,
    locales: Val<'gc>,
    options: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let requested = canonicalize_locale_list(vm, locales)?;
    let options = coerce_options_to_object(vm, options)?;
    get_locale_matcher(vm, options)?;
    let mut supported = Vec::new();
    for tag in requested {
        let Ok(locale) = tag.parse::<Locale>() else {
            continue;
        };
        if best_available(&without_unicode_extension(&locale)).is_some() {
            supported.push(tag);
        }
    }
    array_from_strings(vm, &supported)
}

/// Spec: ECMA-402 §8.3.2 Intl.supportedValuesOf.
fn supported_values_of<'gc>(vm: &mut Interp<'gc>, key: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    let key = vm.to_string(key)?;
    let mut list: Vec<String> = match key.as_str() {
        "calendar" => CALENDARS.iter().map(|s| (*s).to_owned()).collect(),
        "collation" => collator::supported_collations(),
        "numberingSystem" => NUMBERING_SYSTEMS.iter().map(|s| (*s).to_owned()).collect(),
        "currency" => display::available_currencies(),
        "unit" => number::SANCTIONED_UNITS
            .iter()
            .map(|s| (*s).to_owned())
            .collect(),
        "timeZone" => datetime::supported_time_zones(),

        _ => {
            return Err(
                vm.range_error(&format!("invalid key \"{key}\" for Intl.supportedValuesOf"))
            );
        }
    };
    list.sort();
    array_from_strings(vm, &list)
}

/// Calendars with ICU4X arithmetic and CLDR formatting data
/// (`icu_calendar::AnyCalendarKind`), by canonical `-u-ca-` value.
pub(crate) const CALENDARS: &[&str] = &[
    "buddhist",
    "chinese",
    "coptic",
    "dangi",
    "ethioaa",
    "ethiopic",
    "gregory",
    "hebrew",
    "indian",
    "islamic-civil",
    "islamic-tbla",
    "islamic-umalqura",
    "iso8601",
    "japanese",
    "persian",
    "roc",
];

/// Numbering systems with simple digit mappings in CLDR
/// (`numberingSystems.xml`, type `numeric`), all backed by ICU4X decimal
/// digit data.
pub(crate) const NUMBERING_SYSTEMS: &[&str] = &[
    "adlm", "ahom", "arab", "arabext", "bali", "beng", "bhks", "brah", "cakm", "cham", "deva",
    "diak", "fullwide", "gara", "gong", "gonm", "gujr", "gukh", "guru", "hanidec", "hmng", "hmnp",
    "java", "kali", "kawi", "khmr", "knda", "krai", "lana", "lanatham", "laoo", "latn", "lepc",
    "limb", "mathbold", "mathdbl", "mathmono", "mathsanb", "mathsans", "mlym", "modi", "mong",
    "mroo", "mtei", "mymr", "mymrepka", "mymrpao", "mymrshan", "mymrtlng", "nagm", "newa", "nkoo",
    "olck", "onao", "orya", "osma", "outlined", "rohg", "saur", "segment", "shrd", "sind", "sinh",
    "sora", "sund", "sunu", "takr", "talu", "tamldec", "telu", "thai", "tibt", "tirh", "tnsa",
    "tols", "vaii", "wara", "wcho",
];
