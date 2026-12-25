//! Evaluation of names, objects, calls, and the abstract operations the opcodes use.
//!
//! Spec: ECMA-262 §7.1 (ToPrimitive, ToBoolean, ToNumber, ToString, ToObject),
//! §7.2.15–§7.2.16 (equality), §7.3 (object operations), §9.1 (environments),
//! §10.2 (function objects), §13.5–§13.15 (expressions), §14.7 (iteration),
//! §22.2 (RegExp), §25.5 (JSON).

use ae_base::stack;
use ae_gc::Gc;
use ae_js_bytecode::{
    WHEN_DEF, WHEN_FALSY, WHEN_NOT_NULLISH, WHEN_NULLISH, WHEN_TRUTHY, WHEN_UNDEF,
};

use crate::bigint::BigInt;
use crate::cell::{
    JsCell, KIND_ARRAY, KIND_BIGINT, KIND_BOOL, KIND_ERROR, KIND_FINALREG, KIND_FUNCTION, KIND_MAP,
    KIND_NUMBER, KIND_ORDINARY, KIND_PROXY, KIND_REGEXP, KIND_SET, KIND_STRING, KIND_SYMBOL,
    KIND_WEAKMAP, KIND_WEAKREF, KIND_WEAKSET,
};
use crate::native::SYM_TO_PRIMITIVE;
use crate::value::{
    self, TAG_BIGINT, TAG_FALSE, TAG_NULL, TAG_SYMBOL, TAG_TRUE, TAG_UNDEF, TAG_UNINIT,
};

use super::exec_run::{fail_gc, numeric_index, numeric_text};
use super::{
    CallMode, Fail, Hint, Interp, Meta, PKey, Pending, Phase, TryView, Val, VmError, host,
};

mod buffer_ops;
mod exec_ops;
mod shadow_realm;

/// Longest ASCII text [`Interp::with_string_units`] widens instead of caching.
const SHORT_TEXT_UNITS: usize = 64;

/// How many script frames may be live at once.
///
/// Strict calls in tail position keep their frame here, while ECMA-262 §15.10.3
/// lets a script chain them without end. Test262 settles for a chain of 100,000,
/// so the limit has to leave room for that. A small frame takes about 1.2 KiB,
/// which puts endless recursion at some 150 MiB before it is stopped.
const MAX_FRAMES: usize = 1 << 17;

/// How many register and argument slots all live frames may hold together,
/// each [`crate::frame::TAGGED_SLOT_BYTES`] wide: 64 MiB. That is 32 slots a
/// call at [`MAX_FRAMES`]. Larger functions get fewer calls, because what they
/// hold elsewhere grows with their locals and arguments and is far bigger than
/// the slots themselves.
const MAX_LIVE_SLOTS: usize = 1 << 22;

impl<'gc> Interp<'gc> {
    pub(crate) fn fail_to_vm(&mut self, fail: Fail<'gc>) -> VmError {
        match fail {
            Fail::Host(message) => VmError::Host(message),
            Fail::Throw(value) => match self.exception_parts(value) {
                Ok((name, message)) => VmError::Exception { name, message },
                Err(Fail::Host(message)) => VmError::Host(message),
                Err(Fail::Throw(_)) => {
                    VmError::Host("exception while reading an exception".to_owned())
                }
            },
        }
    }

    /// Whether `value` is the engine's own uncaught stack-exhaustion error.
    pub(crate) fn is_stack_overflow_value(&self, value: Val<'gc>) -> bool {
        let Some(cell) = value.cell else {
            return false;
        };
        self.scope.get(cell).is_ok_and(|cell| {
            cell.kind() == KIND_ERROR
                && cell.name() == "RangeError"
                && cell.text() == stack::EXHAUSTED_MESSAGE
        })
    }

    fn exception_parts(&mut self, value: Val<'gc>) -> Result<(String, String), Fail<'gc>> {
        if !self.is_object(value)? {
            return Ok(("Error".to_owned(), self.display(value)?));
        }
        let name = self.get_str(value, "name")?;
        let name = if self.is_undefined(name) {
            // Non-error objects carry no `name` — harness constructors like
            // Test262Error still identify through the constructor, exactly as
            // the reference runners match negative expectations.
            let ctor = self.get_str(value, "constructor")?;
            if self.is_object(ctor)? {
                let ctor_name = self.get_str(ctor, "name")?;
                if self.is_undefined(ctor_name) {
                    "Error".to_owned()
                } else {
                    self.to_string(ctor_name)?
                }
            } else {
                "Error".to_owned()
            }
        } else {
            self.to_string(name)?
        };
        let message = self.get_str(value, "message")?;
        let message = if self.is_undefined(message) {
            String::new()
        } else {
            self.to_string(message)?
        };
        Ok((name, message))
    }

    pub(crate) fn type_name(&mut self, val: Val<'gc>) -> Result<String, Fail<'gc>> {
        // Spec: ECMA-262 §B.5.2 — [[IsHTMLDDA]] objects report `undefined`.
        if let Some(cell) = val.cell {
            if self.kind(cell)? == crate::cell::KIND_HTMLDDA {
                return Ok("undefined".to_owned());
            }
        }
        if self.is_callable(val)? {
            return Ok("function".to_owned());
        }
        if self.is_primitive_string(val)? {
            return Ok("string".to_owned());
        }
        if self.is_null(val) || self.is_object(val)? {
            return Ok("object".to_owned());
        }
        Ok(value::immediate_typeof(val.bits).to_owned())
    }

    pub(crate) fn display(&mut self, val: Val<'gc>) -> Result<String, Fail<'gc>> {
        if let Some(bigint) = self.as_bigint(val) {
            return Ok(bigint.display());
        }
        if self.symbol_id(val).is_some() {
            let id = value::payload(val.bits);
            let desc = self
                .symbols
                .get(value::u32_as_usize(id))
                .and_then(|slot| slot.clone());
            return Ok(match desc {
                Some(text) => format!("Symbol({text})"),
                None => format!("Symbol({id})"),
            });
        }
        if let Some(text) = self.primitive_string(val)? {
            return Ok(text);
        }
        if val.cell.is_none() {
            return Ok(value::display_immediate(val.bits).unwrap_or_else(|| "undefined".to_owned()));
        }
        self.to_string(val)
    }

    pub(crate) fn type_error(&mut self, message: &str) -> Fail<'gc> {
        self.error_fail(self.type_error_proto, "TypeError", message)
    }

    /// A `TypeError` branded by the realm of `callee`, for throws the engine
    /// raises before entering a frame — the callee is not yet on the frame or
    /// native stack, so the ordinary realm branding cannot see it.
    pub(crate) fn type_error_for_callee(&mut self, callee: Val<'gc>, message: &str) -> Fail<'gc> {
        let Some(cell) = callee.cell else {
            return self.type_error(message);
        };
        let Ok(Some(global)) = self.realm_global_of(cell) else {
            return self.type_error(message);
        };
        if global == self.global {
            return self.type_error(message);
        }
        let Ok(ctor) = self.get_str(Val::from_cell(global), "TypeError") else {
            return self.type_error(message);
        };
        let Ok(proto) = self.get_str(ctor, "prototype") else {
            return self.type_error(message);
        };
        let Some(proto) = proto.cell else {
            return self.type_error(message);
        };
        match self.make_error(proto, "TypeError", message) {
            Ok(value) => Fail::Throw(value),
            Err(fail) => fail,
        }
    }

    pub(crate) fn reference_error(&mut self, message: &str) -> Fail<'gc> {
        self.error_fail(self.reference_error_proto, "ReferenceError", message)
    }

    pub(crate) fn syntax_error(&mut self, message: &str) -> Fail<'gc> {
        self.error_fail(self.syntax_error_proto, "SyntaxError", message)
    }

    pub(crate) fn range_error(&mut self, message: &str) -> Fail<'gc> {
        self.error_fail(self.range_error_proto, "RangeError", message)
    }

    /// The error for source text that the parser or a compiler turned down: a
    /// `SyntaxError`, unless what ran out was the stack rather than the
    /// grammar (ECMA-262 §17 lets a program exceed implementation limits).
    pub(crate) fn source_error(&mut self, stack_exhausted: bool, message: &str) -> Fail<'gc> {
        if stack_exhausted {
            self.stack_exhausted()
        } else {
            self.syntax_error(message)
        }
    }

    /// The failure of a compiled pattern's matcher.
    pub(crate) fn match_error(&mut self, err: &ae_regex::RegexError) -> Fail<'gc> {
        if err.is_stack_exhausted() {
            self.stack_exhausted()
        } else {
            host(err.to_string())
        }
    }

    /// The `RangeError` a script sees when it recurses too deeply.
    ///
    /// It is branded with the active realm's own prototype and reads nothing
    /// from script-visible objects: [`Self::error_fail`] resolves the running
    /// builtin's realm through ordinary property reads, which could run a
    /// getter and recurse again with no stack left to do it on.
    #[cold]
    #[inline(never)]
    pub(crate) fn stack_exhausted(&mut self) -> Fail<'gc> {
        match self.make_error(
            self.range_error_proto,
            "RangeError",
            stack::EXHAUSTED_MESSAGE,
        ) {
            Ok(value) => Fail::Throw(value),
            Err(fail) => fail,
        }
    }

    /// Refuses to recurse further once this thread's stack is nearly used up.
    ///
    /// Every path on which script can make the engine call itself passes
    /// through a caller of this method, so unbounded recursion ends in a
    /// catchable `RangeError` instead of a stack overflow.
    #[inline]
    pub(crate) fn check_stack(&mut self) -> Result<(), Fail<'gc>> {
        if stack::exhausted() {
            return Err(self.stack_exhausted());
        }
        Ok(())
    }

    /// Register and argument slots all live frames hold together.
    #[inline]
    pub(crate) fn live_slots(&self) -> usize {
        self.frames.last().map_or(0, |frame| {
            frame
                .slots_below
                .saturating_add(frame.regs.slot_count())
                .saturating_add(frame.args.len())
        })
    }

    /// Refuses another interpreter frame past [`MAX_FRAMES`] or
    /// [`MAX_LIVE_SLOTS`]. Script calling script uses heap, not native stack,
    /// so [`Self::check_stack`] alone would let `function f() { f() }` run
    /// until memory was gone.
    #[inline]
    pub(crate) fn check_frames(&mut self) -> Result<(), Fail<'gc>> {
        if self.frames.len() >= MAX_FRAMES || self.live_slots() >= MAX_LIVE_SLOTS {
            return Err(self.stack_exhausted());
        }
        Ok(())
    }

    pub(crate) fn uri_error(&mut self, message: &str) -> Fail<'gc> {
        self.error_fail(self.uri_error_proto, "URIError", message)
    }

    fn error_fail(&mut self, proto: Gc<'gc, JsCell>, name: &str, message: &str) -> Fail<'gc> {
        // Built-in functions execute in their own realm (ECMA-262 §9.3.1 —
        // the running execution context's Realm is the callee's), so a throw
        // raised inside a cross-realm builtin brands that realm's error
        // prototype. The frame callee carries the creation-realm global, and
        // the intrinsic resolves through its constructor property.
        let proto = self.error_realm_proto(name).unwrap_or(proto);
        match self.make_error(proto, name, message) {
            Ok(value) => Fail::Throw(value),
            Err(fail) => fail,
        }
    }
    fn error_realm_proto(&mut self, name: &str) -> Option<Gc<'gc, JsCell>> {
        self.running_realm_intrinsic(name)
    }

    /// The named intrinsic constructor's `prototype` property in the realm of
    /// the running builtin or frame function (GetFunctionRealm, ECMA-262
    /// §7.3.22), or `None` when that realm is the active one — where the
    /// caller's own intrinsic fields already apply. Builtins whose semantics
    /// allocate from defaults (ToObject's primitive wrappers, error branding)
    /// resolve the intrinsic through this path.
    pub(crate) fn running_realm_intrinsic(&mut self, name: &str) -> Option<Gc<'gc, JsCell>> {
        let callee_cell = self.running_callee_cell()?;
        let global = self.realm_global_of(callee_cell).ok().flatten()?;
        if global == self.global {
            return None;
        }
        let ctor = self.get_str(Val::from_cell(global), name).ok()?;
        let proto = self.get_str(ctor, "prototype").ok()?;
        proto.cell
    }

    pub(crate) fn make_error(
        &mut self,
        proto: Gc<'gc, JsCell>,
        name: &str,
        message: &str,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let err = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_ERROR);
            cell.set_proto(token.field(proto));
            // The `iter_done` bit doubles as the error-data brand: only
            // constructed error instances carry it, which is exactly the
            // population whose inherited `stack` accessor answers a string.
            cell.set_iter_done(true);
            cell.assign_name(name);
            cell.assign_text(message);
            cell
        })?;
        // ECMA-262 §20.5.1.1: only `message` is an own property of a fresh
        // error instance, and only when construction saw a message argument
        // — `name` always inherits through the prototype chain. The internal
        // constructors passing through here always have a message.
        let message_val = self.new_string(message)?;
        self.def_val(
            err,
            &PKey::Str("message".into()),
            message_val,
            true,
            false,
            true,
        )?;
        Ok(Val::from_cell(err))
    }

    fn strict_fail(&mut self, strict: bool, message: &str) -> Result<(), Fail<'gc>> {
        if strict {
            Err(self.type_error(message))
        } else {
            Ok(())
        }
    }

    pub(crate) fn is_nullish(&self, val: Val<'gc>) -> bool {
        self.is_undefined(val) || self.is_null(val)
    }

    pub(crate) fn is_undefined(&self, val: Val<'gc>) -> bool {
        val.cell.is_none() && matches!(value::tag_of(val.bits), Some(TAG_UNDEF | TAG_UNINIT))
    }

    pub(crate) fn is_null(&self, val: Val<'gc>) -> bool {
        val.cell.is_none() && value::tag_of(val.bits) == Some(TAG_NULL)
    }

    pub(crate) fn as_number(&self, val: Val<'gc>) -> Option<f64> {
        if val.cell.is_some() {
            None
        } else {
            value::as_f64(val.bits)
        }
    }

    pub(crate) fn as_bool(&self, val: Val<'gc>) -> Option<bool> {
        if val.cell.is_some() {
            return None;
        }
        match value::tag_of(val.bits) {
            Some(TAG_TRUE) => Some(true),
            Some(TAG_FALSE) => Some(false),
            _ => None,
        }
    }

    pub(crate) fn symbol_id(&self, val: Val<'gc>) -> Option<u32> {
        if val.cell.is_some() || value::tag_of(val.bits) != Some(TAG_SYMBOL) {
            None
        } else {
            Some(value::payload(val.bits))
        }
    }

    pub(crate) fn bigint_id(&self, val: Val<'gc>) -> Option<u32> {
        if val.cell.is_some() || value::tag_of(val.bits) != Some(TAG_BIGINT) {
            None
        } else {
            Some(value::payload(val.bits))
        }
    }

    /// Spec: ECMA-262 §20.4.3.3.1 (`ThisSymbolValue`). Both primitive
    /// Symbols and boxed Symbol objects are valid receivers.
    pub(crate) fn symbol_of(&mut self, val: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        if self.symbol_id(val).is_some() {
            return Ok(val);
        }
        if let Some(cell) = val.cell {
            let cell = self.scope.get(cell).map_err(fail_gc)?;
            if cell.kind() == KIND_SYMBOL {
                return Ok(Val::symbol(cell.primitive_id()));
            }
        }
        Err(self.type_error("Symbol method called on an incompatible receiver"))
    }

    pub(crate) fn symbol_description(&self, id: u32) -> Option<String> {
        self.symbols
            .get(value::u32_as_usize(id))
            .and_then(|slot| slot.clone())
    }

    /// Spec: ECMA-262 §21.2.3.4.1 (ThisBigIntValue).
    pub(crate) fn bigint_of(&mut self, val: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        if self.bigint_id(val).is_some() {
            return Ok(val);
        }
        if let Some(cell) = val.cell {
            let cell = self.scope.get(cell).map_err(fail_gc)?;
            if cell.kind() == KIND_BIGINT {
                return Ok(Val::bigint(cell.primitive_id()));
            }
        }
        Err(self.type_error("BigInt method called on an incompatible receiver"))
    }

    /// The mathematical value behind a `BigInt` immediate, if any
    /// (ECMA-262 §6.1.6.2).
    pub(crate) fn as_bigint(&self, val: Val<'gc>) -> Option<BigInt> {
        let id = self.bigint_id(val)?;
        self.bigints.get(value::u32_as_usize(id)).cloned()
    }

    /// Intern a `BigInt` mathematical value as an immediate.
    pub(crate) fn new_bigint(&mut self, value: BigInt) -> Val<'gc> {
        let Ok(id) = u32::try_from(self.bigints.len()) else {
            return Val::bigint(u32::MAX);
        };
        self.bigints.push(value);
        Val::bigint(id)
    }

    pub(crate) fn symbol_key(&self, id: u32) -> Option<String> {
        self.symbol_registry
            .iter()
            .find(|(_, sym)| *sym == id)
            .map(|(key, _)| key.clone())
    }

    pub(crate) fn new_symbol(&mut self, desc: Option<String>) -> Val<'gc> {
        let Ok(id) = u32::try_from(self.symbols.len()) else {
            return Val::symbol(u32::MAX);
        };
        self.symbols.push(desc);
        Val::symbol(id)
    }

    pub(crate) fn symbol_for(&mut self, key: &str) -> Val<'gc> {
        if let Some((_, id)) = self.symbol_registry.iter().find(|(name, _)| name == key) {
            return Val::symbol(*id);
        }
        let value = self.new_symbol(Some(key.to_owned()));
        if let Some(id) = self.symbol_id(value) {
            self.symbol_registry.push((key.to_owned(), id));
        }
        value
    }

    pub(crate) fn random(&mut self) -> f64 {
        let mut state = self.prng;
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        if state == 0 {
            state = 0xA5A5_5A5A_0123_4567;
        }
        self.prng = state;
        let bits = 0x3ff0_0000_0000_0000 | (state >> 12) & 0x000f_ffff_ffff_ffff;
        f64::from_bits(bits) - 1.0
    }

    pub(crate) fn is_object(&self, val: Val<'gc>) -> Result<bool, Fail<'gc>> {
        let Some(cell) = val.cell else {
            return Ok(false);
        };
        // One verified read supplies both the kind and the flags; a second
        // lookup for the same cell would double the cost of every access.
        let object = self.scope.get(cell).map_err(fail_gc)?;
        Ok(!object.is_primitive_string())
    }

    pub(crate) fn is_callable(&self, val: Val<'gc>) -> Result<bool, Fail<'gc>> {
        let Some(cell) = val.cell else {
            return Ok(false);
        };
        let kind = self.kind(cell)?;
        if kind == KIND_PROXY {
            // The proxy exotic object is created with or without [[Call]]
            // based on the target at creation time (ECMA-262 §10.5), and
            // revocation clears the target/handler links without removing the
            // internal methods — a revoked function proxy is still typeof
            // function even though every invocation of it throws.
            let object = self.scope.get(cell).map_err(fail_gc)?;
            return Ok(object.strict());
        }
        // test262 host contract: the [[IsHTMLDDA]] object is callable and
        // returns null. `typeof` still reports `undefined` because that check
        // runs before this one (ECMA-262 §B.5.2).
        Ok(kind == KIND_FUNCTION || kind == crate::cell::KIND_HTMLDDA)
    }

    pub(crate) fn is_array(&mut self, val: Val<'gc>) -> Result<bool, Fail<'gc>> {
        // ECMA-262 §7.3.4 IsArray: a proxy answers with the array-ness of its
        // target — transitively — and a revoked proxy is a TypeError, never
        // a silent false.
        let mut val = val;
        while let Some(cell) = val.cell {
            let kind = self.kind(cell)?;
            if kind == KIND_ARRAY {
                return Ok(true);
            }
            if kind != KIND_PROXY {
                return Ok(false);
            }
            self.charge_step()?;
            (val, _) = self.proxy_parts(cell)?;
        }
        Ok(false)
    }

    pub(crate) fn is_regexp(&self, val: Val<'gc>) -> Result<bool, Fail<'gc>> {
        let Some(cell) = val.cell else {
            return Ok(false);
        };
        Ok(self.kind(cell)? == KIND_REGEXP)
    }

    pub(crate) fn is_string(&self, val: Val<'gc>) -> Result<bool, Fail<'gc>> {
        let Some(cell) = val.cell else {
            return Ok(false);
        };
        let (kind, derived) = {
            let cell_ref = self.scope.get(cell).map_err(fail_gc)?;
            (cell_ref.kind(), cell_ref.derived())
        };
        Ok(kind == KIND_STRING && !derived)
    }

    /// Whether `val` is a primitive String, without copying its text.
    pub(crate) fn is_primitive_string(&self, val: Val<'gc>) -> Result<bool, Fail<'gc>> {
        let Some(cell) = val.cell else {
            return Ok(false);
        };
        let object = self.scope.get(cell).map_err(fail_gc)?;
        Ok(object.is_primitive_string())
    }

    pub(crate) fn primitive_string(&self, val: Val<'gc>) -> Result<Option<String>, Fail<'gc>> {
        let Some(cell) = val.cell else {
            return Ok(None);
        };
        let snap = {
            let cell_ref = self.scope.get(cell).map_err(fail_gc)?;
            if cell_ref.kind() == KIND_STRING && !cell_ref.derived() && !cell_ref.extensible() {
                Some(cell_ref.text().to_owned())
            } else {
                None
            }
        };
        Ok(snap)
    }

    /// A primitive string's exact UTF-16 code units, or `None` for anything
    /// else. Like [`Self::primitive_string`], String wrapper objects are not
    /// source text (ECMA-262 §19.2.1.1 step 2).
    pub(crate) fn primitive_string_units(
        &mut self,
        val: Val<'gc>,
    ) -> Result<Option<Vec<u16>>, Fail<'gc>> {
        let Some(cell) = val.cell else {
            return Ok(None);
        };
        let primitive = {
            let cell_ref = self.scope.get(cell).map_err(fail_gc)?;
            cell_ref.kind() == KIND_STRING && !cell_ref.derived() && !cell_ref.extensible()
        };
        if !primitive {
            return Ok(None);
        }
        Ok(Some(self.string_units(val)?))
    }

    pub(crate) fn string_text(&self, val: Val<'gc>) -> Result<String, Fail<'gc>> {
        let Some(cell) = val.cell else {
            return Err(host("not a string"));
        };
        let cell_ref = self.scope.get(cell).map_err(fail_gc)?;
        if cell_ref.kind() == KIND_STRING {
            Ok(cell_ref.text().to_owned())
        } else {
            Err(host("not a string"))
        }
    }

    pub(crate) fn string_of(&mut self, val: Val<'gc>) -> Result<String, Fail<'gc>> {
        if val
            .cell
            .is_some_and(|cell| self.kind(cell).is_ok_and(|kind| kind == KIND_STRING))
        {
            return self.string_text(val);
        }
        self.to_string(val)
    }

    pub(crate) fn number_of(&mut self, val: Val<'gc>) -> Result<f64, Fail<'gc>> {
        if let Some(number) = self.as_number(val) {
            return Ok(number);
        }
        if let Some(cell) = val.cell {
            let snap = {
                let cell_ref = self.scope.get(cell).map_err(fail_gc)?;
                (cell_ref.kind() == KIND_NUMBER).then_some(cell_ref.number())
            };
            if let Some(number) = snap {
                return Ok(number);
            }
        }
        Err(self.type_error("Number method called on an incompatible receiver"))
    }

    pub(crate) fn bool_of(&mut self, val: Val<'gc>) -> Result<bool, Fail<'gc>> {
        if let Some(bit) = self.as_bool(val) {
            return Ok(bit);
        }
        if let Some(cell) = val.cell {
            let snap = {
                let cell_ref = self.scope.get(cell).map_err(fail_gc)?;
                (cell_ref.kind() == KIND_BOOL).then_some(cell_ref.number() != 0.0)
            };
            if let Some(bit) = snap {
                return Ok(bit);
            }
        }
        Err(self.type_error("Boolean method called on an incompatible receiver"))
    }

    // These `To*` operations allocate and throw, so the receiver is `&mut`.
    #[allow(clippy::wrong_self_convention)]
    pub(crate) fn to_boolean(&mut self, val: Val<'gc>) -> Result<bool, Fail<'gc>> {
        // Spec: ECMA-262 §7.1.2 (`0n` is the only falsy `BigInt`).
        if let Some(bigint) = self.as_bigint(val) {
            return Ok(!bigint.is_zero());
        }
        if self.is_object(val)? {
            // Spec: ECMA-262 §B.5.3 — [[IsHTMLDDA]] objects are falsy.
            if let Some(cell) = val.cell {
                if self.kind(cell)? == crate::cell::KIND_HTMLDDA {
                    return Ok(false);
                }
            }
            return Ok(true);
        }
        if let Some(text) = self.primitive_string(val)? {
            return Ok(!text.is_empty());
        }
        Ok(value::immediate_truthy(val.bits))
    }

    #[allow(clippy::wrong_self_convention)]
    pub(crate) fn to_number(&mut self, val: Val<'gc>) -> Result<f64, Fail<'gc>> {
        if let Some(number) = self.as_number(val) {
            return Ok(number);
        }
        if self.is_undefined(val) {
            return Ok(f64::NAN);
        }
        if self.is_null(val) {
            return Ok(0.0);
        }
        if let Some(bit) = self.as_bool(val) {
            return Ok(if bit { 1.0 } else { 0.0 });
        }
        if self.symbol_id(val).is_some() {
            return Err(self.type_error("Cannot convert a Symbol value to a number"));
        }
        // Spec: ECMA-262 §7.1.4 (`ToNumber` on a `BigInt` throws `TypeError`).
        if self.bigint_id(val).is_some() {
            return Err(self.type_error("Cannot convert a BigInt value to a number"));
        }
        if let Some(text) = self.primitive_string(val)? {
            return Ok(numeric_text(&text));
        }
        if self.is_object(val)? {
            let prim = self.to_primitive(val, Hint::Number)?;
            return self.to_number(prim);
        }
        Ok(f64::NAN)
    }

    #[allow(clippy::wrong_self_convention)]
    pub(crate) fn to_integer(&mut self, val: Val<'gc>) -> Result<f64, Fail<'gc>> {
        let number = self.to_number(val)?;
        if number.is_nan() {
            Ok(0.0)
        } else if number == 0.0 || !number.is_finite() {
            Ok(number)
        } else {
            Ok(number.trunc())
        }
    }

    /// `ToBigInt` (ECMA-262 §7.1.13): `ToPrimitive` with the number hint,
    /// then the type table. A Number primitive is a `TypeError` here; only
    /// the `BigInt` function itself converts Numbers.
    #[allow(clippy::wrong_self_convention)]
    pub(crate) fn to_bigint(&mut self, val: Val<'gc>) -> Result<BigInt, Fail<'gc>> {
        let prim = self.to_primitive(val, Hint::Number)?;
        self.bigint_from_prim(prim, false)
    }

    /// The conversion performed by `BigInt(value)` (ECMA-262 §21.2.1.1):
    /// like [`Self::to_bigint`], except a Number primitive goes through
    /// `NumberToBigInt`.
    pub(crate) fn bigint_from_value(&mut self, val: Val<'gc>) -> Result<BigInt, Fail<'gc>> {
        let prim = self.to_primitive(val, Hint::Number)?;
        self.bigint_from_prim(prim, true)
    }

    fn bigint_from_prim(
        &mut self,
        prim: Val<'gc>,
        allow_number: bool,
    ) -> Result<BigInt, Fail<'gc>> {
        // Spec: ECMA-262 §7.1.13 (the `ToBigInt` table) and §21.2.1.1
        // (`NumberToBigInt` for the `BigInt` function only).
        if let Some(bigint) = self.as_bigint(prim) {
            return Ok(bigint);
        }
        if let Some(number) = self.as_number(prim) {
            if !allow_number {
                return Err(self.type_error("Cannot convert a Number value to a BigInt"));
            }
            return BigInt::from_number(number).ok_or_else(|| {
                self.range_error(
                    "The number cannot be converted to a BigInt because it is not an integer",
                )
            });
        }
        if let Some(text) = self.primitive_string(prim)? {
            // `StringToBigInt` (ECMA-262 §7.1.14); failure is a `SyntaxError`.
            return BigInt::parse_string(&text)
                .ok_or_else(|| self.syntax_error("Cannot convert string to a BigInt"));
        }
        if let Some(bit) = self.as_bool(prim) {
            return Ok(if bit { BigInt::one() } else { BigInt::zero() });
        }
        if self.symbol_id(prim).is_some() {
            return Err(self.type_error("Cannot convert a Symbol value to a BigInt"));
        }
        // Undefined and Null rows of the table; `to_primitive` never returns
        // an Object, so nothing else reaches here.
        Err(self.type_error("Cannot convert undefined or null to a BigInt"))
    }

    /// `ToIndex` (ECMA-262 §7.1.22), through `ToIntegerOrInfinity`
    /// (§7.1.5): `undefined` is 0, a negative integer is a `RangeError`,
    /// and the result is clamped to 2^53 - 1.
    #[allow(clippy::wrong_self_convention)]
    pub(crate) fn to_index(&mut self, val: Val<'gc>) -> Result<u64, Fail<'gc>> {
        if self.is_undefined(val) {
            return Ok(0);
        }
        let integer = self.to_integer(val)?;
        // Spec: ECMA-262 §7.1.20 ToIndex — the valid range is 0 to 2^53 − 1;
        // infinities and anything at or above 2^53 are RangeErrors, never
        // clamps.
        if integer < 0.0 || integer >= 9_007_199_254_740_992.0 {
            return Err(self.range_error("Index is out of range"));
        }
        Ok(BigInt::from_number(integer)
            .and_then(|value| value.to_u64())
            .unwrap_or(0))
    }

    /// `ToLength` (ECMA-262 §7.1.20): `ToIntegerOrInfinity` clamped into
    /// `0 ..= 2^53 - 1`. Used by `RegExpBuiltinExec` for `lastIndex`, where a
    /// negative cursor becomes zero rather than a `RangeError`.
    #[allow(clippy::wrong_self_convention)]
    pub(crate) fn to_length(&mut self, val: Val<'gc>) -> Result<f64, Fail<'gc>> {
        let integer = self.to_integer(val)?;
        if integer.is_nan() || integer <= 0.0 {
            Ok(0.0)
        } else {
            Ok(integer.min(9_007_199_254_740_991.0))
        }
    }

    #[allow(clippy::wrong_self_convention)]
    pub(crate) fn to_string(&mut self, val: Val<'gc>) -> Result<String, Fail<'gc>> {
        if self.symbol_id(val).is_some() {
            return Err(self.type_error("Cannot convert a Symbol value to a string"));
        }
        // Spec: ECMA-262 §7.1.17 via `BigInt::toString` at radix 10.
        if let Some(bigint) = self.as_bigint(val) {
            return Ok(bigint.to_string_radix10());
        }
        if let Some(text) = self.primitive_string(val)? {
            return Ok(text);
        }
        if let Some(number) = self.as_number(val) {
            return Ok(value::display_number(number));
        }
        if self.is_undefined(val) {
            return Ok("undefined".to_owned());
        }
        if self.is_null(val) {
            return Ok("null".to_owned());
        }
        if let Some(bit) = self.as_bool(val) {
            return Ok(if bit {
                "true".to_owned()
            } else {
                "false".to_owned()
            });
        }
        if self.is_object(val)? {
            let prim = self.to_primitive(val, Hint::String)?;
            if self.is_object(prim)? {
                return Err(self.type_error("Cannot convert object to primitive"));
            }
            return self.to_string(prim);
        }
        Ok("undefined".to_owned())
    }

    #[allow(clippy::wrong_self_convention)]
    pub(crate) fn to_object(&mut self, val: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        if self.is_nullish(val) {
            return Err(self.type_error("Cannot convert undefined or null to object"));
        }
        if self.is_object(val)? {
            return Ok(val);
        }
        if self.is_primitive_string(val)? {
            let units = self.string_units(val)?;
            return self.new_string_box_units(&units);
        }
        if let Some(number) = self.as_number(val) {
            return self.new_number_box(number);
        }
        if let Some(bit) = self.as_bool(val) {
            return self.new_bool_box(bit);
        }
        // Spec: ECMA-262 §7.1.18 (ToObject on a Symbol).
        if let Some(id) = self.symbol_id(val) {
            let proto = self.symbol_proto;
            let cell = self.alloc_with(|token| {
                let mut cell = JsCell::blank(KIND_SYMBOL);
                cell.set_proto(token.field(proto));
                cell.set_primitive_id(id);
                cell
            })?;
            return Ok(Val::from_cell(cell));
        }
        // Spec: ECMA-262 §7.1.18 (ToObject on a BigInt).
        if let Some(id) = self.bigint_id(val) {
            // A cross-realm `Object(1n)` wraps with its own realm's
            // %BigInt.prototype%, not the caller's (ECMA-262 §7.1.18 step 4
            // via the running builtin's function realm).
            let proto = self
                .running_realm_intrinsic("BigInt")
                .unwrap_or(self.bigint_proto);
            let cell = self.alloc_with(|token| {
                let mut cell = JsCell::blank(KIND_BIGINT);
                cell.set_proto(token.field(proto));
                cell.set_primitive_id(id);
                cell
            })?;
            return Ok(Val::from_cell(cell));
        }
        Err(self.type_error("Cannot convert value to object"))
    }

    /// Spec: ECMA-262 §7.1.19 (`ToPropertyKey`). `ToPrimitive` with the
    /// string hint happens first; a Symbol result is the key itself rather
    /// than being passed through `ToString`.
    #[allow(clippy::wrong_self_convention)]
    pub(crate) fn to_property_key(&mut self, val: Val<'gc>) -> Result<PKey, Fail<'gc>> {
        // A primitive string is its own `ToString`, so its text is read in place.
        if let Some(cell) = val.cell {
            let object = self.scope.get(cell).map_err(fail_gc)?;
            if object.is_primitive_string() {
                return Ok(super::exec_run::parse_key(object.text()));
            }
        }
        let prim = if self.is_object(val)? {
            self.to_primitive(val, Hint::String)?
        } else {
            val
        };
        if let Some(id) = self.symbol_id(prim) {
            return Ok(PKey::Sym(id));
        }
        // `ToString` of an integral Number in `0..=2^32 - 2` is exactly its
        // decimal spelling — no sign, exponent, or leading zero — so the key is
        // already known without formatting a string only to parse it back into
        // an index (ECMA-262 §7.1.21, §10.4.2.2). Index-lit array stores run
        // through here once per element write.
        if let Some(index) = numeric_index(prim) {
            return Ok(PKey::Index(index));
        }
        let text = self.to_string(prim)?;
        Ok(super::exec_run::parse_key(&text))
    }

    #[allow(clippy::wrong_self_convention)]
    pub(crate) fn to_primitive(
        &mut self,
        val: Val<'gc>,
        hint: Hint,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !self.is_object(val)? {
            return Ok(val);
        }
        // Spec: ECMA-262 §7.1.1, §7.1.1.1. Each method lookup and
        // coercion attempt can run script before the next one.
        self.with_native_roots(|vm| {
            let receiver = vm.root_native(val);
            let exotic = vm.get(val, PKey::Sym(SYM_TO_PRIMITIVE), val)?;
            // ECMA-262 §7.1.1 GetMethod: null and undefined both mean "absent"
            // and fall through to ordinary conversion — only a present
            // non-callable value is a TypeError.
            if !vm.is_nullish(exotic) {
                if !vm.is_callable(exotic)? {
                    return Err(vm.type_error("@@toPrimitive is not a function"));
                }
                let hint_text = match hint {
                    Hint::String => "string",
                    Hint::Number => "number",
                    Hint::Default => "default",
                };
                let hint_val = vm.new_string(hint_text)?;
                let result =
                    vm.call_value(exotic, receiver.get(vm), &[hint_val], CallMode::Call)?;
                if vm.is_object(result)? {
                    return Err(vm.type_error("@@toPrimitive returned an object"));
                }
                return Ok(result);
            }
            let order: [&str; 2] = match hint {
                Hint::String => ["toString", "valueOf"],
                Hint::Number | Hint::Default => ["valueOf", "toString"],
            };
            for name in order {
                let method = vm.get_str(receiver.get(vm), name)?;
                if !vm.is_callable(method)? {
                    continue;
                }
                let result = vm.call_value(method, receiver.get(vm), &[], CallMode::Call)?;
                if !vm.is_object(result)? {
                    return Ok(result);
                }
            }
            Err(vm.type_error("Cannot convert object to primitive"))
        })
    }

    pub(crate) fn strict_eq(&mut self, left: Val<'gc>, right: Val<'gc>) -> Result<bool, Fail<'gc>> {
        if let (Some(a), Some(b)) = (self.as_number(left), self.as_number(right)) {
            return Ok(value::number_strict_eq(a, b));
        }
        if let (Some(a), Some(b)) = (left.cell, right.cell) {
            let a_obj = self.scope.get(a).map_err(fail_gc)?;
            let b_obj = self.scope.get(b).map_err(fail_gc)?;
            // Only unboxed `(KIND_STRING, false, false)` cells are primitive
            // strings; `new String(...)` wrapper objects compare by identity
            // (ECMA-262 §7.2.15).
            let a_prim_str = matches!(
                (a_obj.kind(), a_obj.derived(), a_obj.extensible()),
                (KIND_STRING, false, false)
            );
            let b_prim_str = matches!(
                (b_obj.kind(), b_obj.derived(), b_obj.extensible()),
                (KIND_STRING, false, false)
            );
            if a_prim_str && b_prim_str {
                if a.compressed().raw() == b.compressed().raw() {
                    return Ok(true);
                }
                // Spec: ECMA-262 §6.1.4 & §7.2.15 — compare UTF-16 code units
                // without allocating temporary `String`/`Vec<u16>` buffers.
                let a_units = a_obj.code_units_slice();
                let b_units = b_obj.code_units_slice();
                return Ok(match (a_units.is_empty(), b_units.is_empty()) {
                    (true, true) => a_obj.text() == b_obj.text(),
                    (false, false) => a_units == b_units,
                    (false, true) => a_units.iter().copied().eq(b_obj.text().encode_utf16()),
                    (true, false) => b_units.iter().copied().eq(a_obj.text().encode_utf16()),
                });
            }
            if !a_prim_str && !b_prim_str {
                return Ok(a.compressed().raw() == b.compressed().raw());
            }
        }
        if let (Some(a), Some(b)) = (self.symbol_id(left), self.symbol_id(right)) {
            return Ok(a == b);
        }
        // Spec: ECMA-262 §7.2.16 (`BigInt::equal` on the mathematical values).
        if let (Some(a), Some(b)) = (self.as_bigint(left), self.as_bigint(right)) {
            return Ok(a == b);
        }
        if let (Some(a), Some(b)) = (self.as_bool(left), self.as_bool(right)) {
            return Ok(a == b);
        }
        if self.is_undefined(left) && self.is_undefined(right)
            || self.is_null(left) && self.is_null(right)
        {
            return Ok(true);
        }
        Ok(false)
    }

    pub(crate) fn same_value_zero(
        &mut self,
        left: Val<'gc>,
        right: Val<'gc>,
    ) -> Result<bool, Fail<'gc>> {
        if let (Some(a), Some(b)) = (self.as_number(left), self.as_number(right)) {
            return Ok(a.is_nan() && b.is_nan() || value::number_strict_eq(a, b));
        }
        self.strict_eq(left, right)
    }

    /// `SameValue` (ECMA-262 §7.2.11): NaN is the same value as itself,
    /// while positive and negative zero remain distinct.
    pub(crate) fn same_value(
        &mut self,
        left: Val<'gc>,
        right: Val<'gc>,
    ) -> Result<bool, Fail<'gc>> {
        if let (Some(a), Some(b)) = (self.as_number(left), self.as_number(right)) {
            if a.is_nan() || b.is_nan() {
                return Ok(a.is_nan() && b.is_nan());
            }
            if a == 0.0 && b == 0.0 {
                return Ok(a.is_sign_negative() == b.is_sign_negative());
            }
            return Ok(a == b);
        }
        self.strict_eq(left, right)
    }

    /// The `[[IsHTMLDDA]]` brand check (ECMA-262 §B.5.4): such an object is
    /// loosely equal to `null` and `undefined`, and calling it returns `null`.
    fn is_html_dda(&self, value: Val<'gc>) -> Result<bool, Fail<'gc>> {
        match value.cell {
            Some(cell) => Ok(self.kind(cell)? == crate::cell::KIND_HTMLDDA),
            None => Ok(false),
        }
    }

    fn loose_eq(&mut self, left: Val<'gc>, right: Val<'gc>) -> Result<bool, Fail<'gc>> {
        // `x == null` converts nothing: null and undefined equal only each other
        // and, per ECMA-262 §B.5.4, an [[IsHTMLDDA]] object.
        match (self.is_nullish(left), self.is_nullish(right)) {
            (true, true) => return Ok(true),
            (true, false) => return self.is_html_dda(right),
            (false, true) => return self.is_html_dda(left),
            (false, false) => {}
        }
        // Every `ToPrimitive` below runs page script, and each branch reads the
        // other operand afterwards. Both operands are native roots that the
        // body rereads through their pins, so a `valueOf` that scavenges the
        // nursery cannot leave a moved value in the comparison (SPEC.md §9).
        self.with_native_roots(|vm| {
            let left = vm.root_native(left);
            let right = vm.root_native(right);
            if vm.strict_eq(left.get(vm), right.get(vm))? {
                return Ok(true);
            }
            // Spec: ECMA-262 §7.2.14 `BigInt` steps (vs String via
            // `StringToBigInt`, vs Number mathematically, vs Object via
            // `ToPrimitive`). A Boolean other side falls through to the generic
            // Boolean-to-Number step below.
            if let Some(bigint) = vm.as_bigint(left.get(vm)) {
                if let Some(text) = vm.primitive_string(right.get(vm))? {
                    return Ok(BigInt::parse_string(&text).is_some_and(|parsed| parsed == bigint));
                }
                if let Some(number) = vm.as_number(right.get(vm)) {
                    return Ok(bigint.cmp_f64(number) == Some(core::cmp::Ordering::Equal));
                }
                if vm.is_object(right.get(vm))? {
                    let prim = vm.to_primitive(right.get(vm), Hint::Default)?;
                    return vm.loose_eq(left.get(vm), prim);
                }
            }
            if let Some(bigint) = vm.as_bigint(right.get(vm)) {
                if let Some(text) = vm.primitive_string(left.get(vm))? {
                    return Ok(BigInt::parse_string(&text).is_some_and(|parsed| parsed == bigint));
                }
                if let Some(number) = vm.as_number(left.get(vm)) {
                    return Ok(bigint.cmp_f64(number) == Some(core::cmp::Ordering::Equal));
                }
                if vm.is_object(left.get(vm))? {
                    let prim = vm.to_primitive(left.get(vm), Hint::Default)?;
                    return vm.loose_eq(prim, right.get(vm));
                }
            }
            if let Some(number) = vm.as_number(left.get(vm)) {
                if vm.is_primitive_string(right.get(vm))? {
                    let other = vm.to_number(right.get(vm))?;
                    return Ok(value::number_strict_eq(number, other));
                }
                if vm.as_bool(right.get(vm)).is_some() {
                    let other = vm.to_number(right.get(vm))?;
                    return vm.loose_eq(left.get(vm), Val::number(other));
                }
                if vm.is_object(right.get(vm))? {
                    let prim = vm.to_primitive(right.get(vm), Hint::Default)?;
                    return vm.loose_eq(left.get(vm), prim);
                }
            }
            if let Some(number) = vm.as_number(right.get(vm)) {
                if vm.is_primitive_string(left.get(vm))? {
                    let other = vm.to_number(left.get(vm))?;
                    return Ok(value::number_strict_eq(other, number));
                }
                if vm.as_bool(left.get(vm)).is_some() {
                    let other = vm.to_number(left.get(vm))?;
                    return vm.loose_eq(Val::number(other), right.get(vm));
                }
                if vm.is_object(left.get(vm))? {
                    let prim = vm.to_primitive(left.get(vm), Hint::Default)?;
                    return vm.loose_eq(prim, right.get(vm));
                }
            }
            if vm.as_bool(left.get(vm)).is_some() {
                let other = vm.to_number(left.get(vm))?;
                return vm.loose_eq(Val::number(other), right.get(vm));
            }
            if vm.as_bool(right.get(vm)).is_some() {
                let other = vm.to_number(right.get(vm))?;
                return vm.loose_eq(left.get(vm), Val::number(other));
            }
            let left_object = vm.is_object(left.get(vm))?;
            let right_string = vm.is_primitive_string(right.get(vm))?;
            let right_symbol = vm.symbol_id(right.get(vm)).is_some();
            if left_object && (right_string || right_symbol) {
                let prim = vm.to_primitive(left.get(vm), Hint::Default)?;
                return vm.loose_eq(prim, right.get(vm));
            }
            let right_object = vm.is_object(right.get(vm))?;
            let left_string = vm.is_primitive_string(left.get(vm))?;
            let left_symbol = vm.symbol_id(left.get(vm)).is_some();
            if right_object && (left_string || left_symbol) {
                let prim = vm.to_primitive(right.get(vm), Hint::Default)?;
                return vm.loose_eq(left.get(vm), prim);
            }
            Ok(false)
        })
    }

    pub(crate) fn new_object(&mut self) -> Result<Val<'gc>, Fail<'gc>> {
        self.alloc_ordinary(self.object_proto)
    }

    pub(crate) fn new_array(&mut self) -> Result<Val<'gc>, Fail<'gc>> {
        let proto = self.array_proto;
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_ARRAY);
            cell.set_proto(token.field(proto));
            cell
        })?;
        Ok(Val::from_cell(cell))
    }

    /// Spec: ECMA-262 §10.4.2.3 (`ArraySpeciesCreate`). Methods returning new
    /// arrays consult the receiver's constructor `@@species`; anything but an
    /// array receiver, or a nullish species, falls back to `ArrayCreate`.
    pub(crate) fn array_species_create(
        &mut self,
        exemplar: Val<'gc>,
        len: f64,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        // ToLength first; the 2^32-1 ArrayCreate limit applies only to the
        // default-array fallback, not to a user species constructor.
        let len = if len.is_nan() || len <= 0.0 {
            0.0
        } else {
            len.min(9_007_199_254_740_991.0).trunc()
        };
        let is_arr = self.is_array(exemplar)?;
        if !is_arr {
            return self.array_create_len(len);
        }
        let mut ctor = self.get_str(exemplar, "constructor")?;
        // ECMA-262 §10.4.2.3 step 6: a constructor from a different realm
        // that IS that realm's %Array% intrinsic resets to undefined before
        // the @@species read — the species getter never observes it.
        if self.is_constructor(ctor)?
            && let Some(ctor_cell) = ctor.cell
        {
            let ctor_global = self
                .scope
                .read_field(ctor_cell, |c| c.realm())
                .ok()
                .flatten();
            if let Some(ctor_global) = ctor_global
                && ctor_global != self.global
            {
                let realm_array = self.get_str(Val::from_cell(ctor_global), "Array")?;
                if realm_array.cell == Some(ctor_cell) {
                    ctor = Val::undef();
                }
            }
        }
        // ECMA-262 §10.4.2.3 step 4: any object constructor value invites
        // the @@species read — even a non-constructor — and only the
        // resolution's own constructor check may reject it downstream.
        if self.is_object(ctor)? {
            let sp = self.get(ctor, PKey::Sym(crate::native::SYM_SPECIES), ctor)?;
            // Null species normalizes to undefined per step 4.b, and undefined
            // means the default `ArrayCreate` — the branches therefore merge.
            if self.is_nullish(sp) {
                return self.array_create_len(len);
            }
            return self.construct(sp, vec![Val::number(len)]);
        }
        // Steps 5-6: undefined falls back to the default array, while any
        // other non-object constructor value is a TypeError — a null or
        // primitive constructor never silently degrades to ArrayCreate.
        if self.is_undefined(ctor) {
            return self.array_create_len(len);
        }
        Err(self.type_error("Array species constructor is neither an object nor undefined"))
    }

    /// ArrayCreate(length): a sparse Array exotic object whose length is
    /// set without materializing elements.
    fn array_create_len(&mut self, len: f64) -> Result<Val<'gc>, Fail<'gc>> {
        if len > 4_294_967_295.0 {
            return Err(self.range_error("Invalid array length"));
        }
        let out = self.new_array()?;
        self.set_length(out, len)?;
        Ok(out)
    }

    /// Empty Map exotic object (ECMA-262 §24.1.1).
    pub(crate) fn new_map(&mut self) -> Result<Val<'gc>, Fail<'gc>> {
        let proto = self.map_proto;
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_MAP);
            cell.set_proto(token.field(proto));
            cell
        })?;
        Ok(Val::from_cell(cell))
    }

    /// Empty Set exotic object (ECMA-262 §24.2.1).
    pub(crate) fn new_set(&mut self) -> Result<Val<'gc>, Fail<'gc>> {
        let proto = self.set_proto;
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_SET);
            cell.set_proto(token.field(proto));
            cell
        })?;
        Ok(Val::from_cell(cell))
    }

    /// Empty WeakMap (ECMA-262 §24.3.1.1). The id selects one ephemeron table.
    pub(crate) fn new_weak_map(&mut self) -> Result<Val<'gc>, Fail<'gc>> {
        let raw = self.scope.create_ephemeron_map().0;
        let id = u32::try_from(raw).map_err(|_| host("WeakMap id exhausted"))?;
        let proto = self.weak_map_proto;
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_WEAKMAP);
            cell.set_proto(token.field(proto));
            cell.set_primitive_id(id);
            cell
        })?;
        Ok(Val::from_cell(cell))
    }

    /// Empty WeakSet (ECMA-262 §24.4.1.1). The id selects one ephemeron table.
    pub(crate) fn new_weak_set(&mut self) -> Result<Val<'gc>, Fail<'gc>> {
        let raw = self.scope.create_ephemeron_map().0;
        let id = u32::try_from(raw).map_err(|_| host("WeakSet id exhausted"))?;
        let proto = self.weak_set_proto;
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_WEAKSET);
            cell.set_proto(token.field(proto));
            cell.set_primitive_id(id);
            cell
        })?;
        Ok(Val::from_cell(cell))
    }

    /// `new WeakRef(target)` (ECMA-262 §24.5.1.1). The target must satisfy
    /// CanBeHeldWeakly — an object, or a symbol outside the global registry.
    /// Object targets live in the GC weak table behind an external handle;
    /// symbol targets never collect, so the id stores directly.
    pub(crate) fn weak_ref_ctor(
        &mut self,
        target: Val<'gc>,
        construct: bool,
        new_target: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !construct {
            return Err(self.type_error("WeakRef constructor cannot be invoked without 'new'"));
        }
        let mut handle_raw = 0u32;
        let mut symbol_bits = 0.0f64;
        if self.is_object(target)? {
            let Some(target_cell) = target.cell else {
                return Err(self.type_error("WeakRef target must be an object"));
            };
            let weak = self.scope.weak(target_cell).map_err(fail_gc)?;
            let handle = self
                .scope
                .insert_external(ae_gc::external_table::ExternalTypeTag::WEAK_REF, weak)
                .map_err(fail_gc)?;
            handle_raw = handle.raw();
        } else if let Some(id) = self.symbol_id(target) {
            // Registered symbols must stay strongly reachable through the
            // registry itself, so they cannot be held weakly (ECMA-262
            // §24.5.1.1 step 2, CanBeHeldWeakly).
            if self.symbol_key(id).is_some() {
                return Err(self.type_error("WeakRef target must not be a registered symbol"));
            }
            symbol_bits = f64::from(id);
        } else {
            return Err(self.type_error("WeakRef target must be an object or symbol"));
        }
        let proto = self.weak_ref_proto;
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_WEAKREF);
            cell.set_proto(token.field(proto));
            cell.set_primitive_id(handle_raw);
            cell.set_length(symbol_bits);
            cell
        })?;
        crate::native::apply_new_target(self, Val::from_cell(cell), new_target)
    }

    /// `WeakRef.prototype.deref` (ECMA-262 §24.5.2.2). Object targets upgrade
    /// through the weak table — a collected target reads as undefined — while
    /// symbol targets are immortal and always resolve.
    pub(crate) fn weak_ref_deref(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("WeakRef deref receiver must be a WeakRef"));
        };
        if self.scope.get(cell).map_err(fail_gc)?.kind() != KIND_WEAKREF {
            return Err(self.type_error("WeakRef deref receiver must be a WeakRef"));
        }
        let (handle_raw, symbol_bits) = {
            let state = self.scope.get(cell).map_err(fail_gc)?;
            (state.primitive_id(), state.length())
        };
        if handle_raw == 0 {
            return Ok(Val::symbol(symbol_bits as u32));
        }
        let weak = self
            .scope
            .external::<ae_gc::weak::WeakRef<JsCell>>(
                ae_gc::external_table::ExternalHandle::from_raw(handle_raw),
                ae_gc::external_table::ExternalTypeTag::WEAK_REF,
            )
            .map_err(fail_gc)?
            .clone();
        match self.scope.upgrade_weak::<JsCell>(&weak).map_err(fail_gc)? {
            Some(target) => Ok(Val::from_cell(target)),
            None => Ok(Val::undef()),
        }
    }

    /// `new FinalizationRegistry(cleanupCallback)` (ECMA-262 §24.6.1.1).
    /// The callback must be callable; the registry id selects the GC
    /// finalization table entries that will belong to this registry once
    /// object registrations wire into it.
    pub(crate) fn final_reg_ctor(
        &mut self,
        cleanup: Val<'gc>,
        construct: bool,
        new_target: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !construct {
            return Err(
                self.type_error("FinalizationRegistry constructor cannot be invoked without 'new'")
            );
        }
        if !self.is_callable(cleanup)? {
            return Err(self.type_error("FinalizationRegistry cleanup callback must be callable"));
        }
        let raw = self.scope.create_finalization_registry().0;
        let id = u32::try_from(raw).map_err(|_| host("FinalizationRegistry id exhausted"))?;
        let proto = self.final_reg_proto;
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_FINALREG);
            cell.set_proto(token.field(proto));
            cell.set_primitive_id(id);
            cell
        })?;
        let created = Val::from_cell(cell);
        // The cleanup callback rides on the registry object itself so the
        // eventual cleanup jobs can reach it — stored as an own property
        // under a private key shape the object model already carries.
        crate::native::apply_new_target(self, created, new_target)
    }

    /// `FinalizationRegistry.prototype.register` (ECMA-262 §24.6.2.2).
    /// Registrations bookkeep in the registry's entry list keyed by exact
    /// token identity — object targets stay unreferenced so the weak
    /// semantics hold, while immortal symbol targets store directly.
    pub(crate) fn final_reg_register(
        &mut self,
        this: Val<'gc>,
        target: Val<'gc>,
        held: Val<'gc>,
        token: Val<'gc>,
        has_token: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.final_reg_cell(this)?;
        if !self.can_be_held_weakly(target)? {
            return Err(self.type_error(
                "FinalizationRegistry target must be an object or unregistered symbol",
            ));
        }
        if self.same_value(target, held)? {
            return Err(self.type_error("FinalizationRegistry target and held value must differ"));
        }
        if has_token && !self.is_undefined(token) && !self.can_be_held_weakly(token)? {
            return Err(self
                .type_error("FinalizationRegistry unregister token must be an object or symbol"));
        }
        let entry_token = if has_token { token } else { Val::undef() };
        // Object targets deliberately store `undefined` in the value slot —
        // the bookkeeping proves a registration existed for `unregister`'s
        // boolean without strongly retaining the target. Symbol targets are
        // immortal, so storing them costs nothing.
        let stored_target = if self.is_object(target)? {
            Val::undef()
        } else {
            target
        };
        self.scope
            .mutate_cell(cell, |object, barrier| {
                let mut entry = crate::cell::MapEntry {
                    key: crate::cell::Slot::undef(),
                    value: crate::cell::Slot::undef(),
                    empty: false,
                };
                crate::exec::exec_run::write_slot(barrier, &mut entry.key, entry_token);
                crate::exec::exec_run::write_slot(barrier, &mut entry.value, stored_target);
                object.extra_mut().entries_mut().push(entry);
            })
            .map_err(fail_gc)?;
        Ok(Val::undef())
    }

    /// `FinalizationRegistry.prototype.unregister` (ECMA-262 §24.6.2.3).
    /// Removes every registration keyed by the token and reports whether any
    /// existed.
    pub(crate) fn final_reg_unregister(
        &mut self,
        this: Val<'gc>,
        token: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.final_reg_cell(this)?;
        if !self.can_be_held_weakly(token)? {
            return Err(self
                .type_error("FinalizationRegistry unregister token must be an object or symbol"));
        }
        let len = self.scope.get(cell).map_err(fail_gc)?.entries_slice().len();
        let mut drop_indices = Vec::new();
        for index in 0..len {
            let key_val = self.map_slot(cell, index, true)?;
            if self.same_value(key_val, token)? {
                drop_indices.push(index);
            }
        }
        let removed = !drop_indices.is_empty();
        if removed {
            self.scope
                .mutate_cell(cell, |object, _barrier| {
                    let entries = object.extra_mut().entries_mut();
                    let mut remaining = Vec::with_capacity(entries.len());
                    for (index, entry) in std::mem::take(entries).into_iter().enumerate() {
                        if !drop_indices.contains(&index) {
                            remaining.push(entry);
                        }
                    }
                    *entries = remaining;
                })
                .map_err(fail_gc)?;
        }
        Ok(Val::bool(removed))
    }

    /// Receiver validation shared by every `DisposableStack` method —
    /// anything without the internal resource-list shape is a TypeError
    /// (ECMA-262 §27.3.3 internal slots requirement).
    fn disp_stack_cell(&mut self, this: Val<'gc>) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("DisposableStack method on incompatible receiver"));
        };
        if self.kind(cell)? != crate::cell::KIND_DISPOSABLE {
            return Err(self.type_error("DisposableStack method on incompatible receiver"));
        }
        Ok(cell)
    }

    fn disp_stack_is_disposed(&mut self, cell: Gc<'gc, JsCell>) -> Result<bool, Fail<'gc>> {
        Ok(self.scope.get(cell).map_err(fail_gc)?.iter_done())
    }

    /// Push one resource entry. `kind` selects the disposal calling
    /// convention: 0 = use-style (`method` invoked with the resource as
    /// `this`), 1 = adopt-style (`method(undefined, resource)`), 2 = defer
    /// (`method(undefined)`). Entries ride in the cell's entries vec keyed by
    /// small record objects so every participant is GC-visible.
    fn disp_stack_push(
        &mut self,
        cell: Gc<'gc, JsCell>,
        value: Val<'gc>,
        method: Val<'gc>,
        kind: u8,
    ) -> Result<(), Fail<'gc>> {
        let entry_obj = self.new_object()?;
        self.create_data_str(entry_obj, "v", value)?;
        self.create_data_str(entry_obj, "m", method)?;
        self.create_data_str(entry_obj, "k", Val::number(f64::from(kind)))?;
        self.scope
            .mutate_cell(cell, |object, barrier| {
                let mut entry = crate::cell::MapEntry {
                    key: crate::cell::Slot::undef(),
                    value: crate::cell::Slot::undef(),
                    empty: false,
                };
                crate::exec::exec_run::write_slot(barrier, &mut entry.key, entry_obj);
                object.extra_mut().entries_mut().push(entry);
            })
            .map_err(fail_gc)?;
        Ok(())
    }

    /// `new DisposableStack()` (ECMA-262 §27.3.1.1) — no arguments; the
    /// instance starts empty and undisposed.
    pub(crate) fn disp_stack_ctor(
        &mut self,
        construct: bool,
        new_target: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !construct {
            return Err(
                self.type_error("DisposableStack constructor cannot be invoked without 'new'")
            );
        }
        let proto = self.disposable_proto;
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(crate::cell::KIND_DISPOSABLE);
            cell.set_proto(token.field(proto));
            cell
        })?;
        crate::native::apply_new_target(self, Val::from_cell(cell), new_target)
    }

    /// `DisposableStack.prototype.use` (ECMA-262 §27.3.3.2): null-ish values
    /// pass through untracked; anything else must expose a callable
    /// `@@dispose` method, which registers use-style.
    pub(crate) fn disp_stack_use(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.disp_stack_cell(this)?;
        if self.disp_stack_is_disposed(cell)? {
            return Err(self.reference_error("DisposableStack is already disposed"));
        }
        if self.is_undefined(value) || self.is_null(value) {
            return Ok(value);
        }
        let method = self.get(value, PKey::Sym(crate::native::SYM_DISPOSE), value)?;
        if !self.is_callable(method)? {
            return Err(self.type_error("value does not expose a callable Symbol.dispose method"));
        }
        self.disp_stack_push(cell, value, method, 0)?;
        Ok(value)
    }

    /// `DisposableStack.prototype.adopt` (ECMA-262 §27.3.3.1) — registers an
    /// arbitrary cleanup callable to receive the value as its argument.
    pub(crate) fn disp_stack_adopt(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
        on_dispose: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.disp_stack_cell(this)?;
        if self.disp_stack_is_disposed(cell)? {
            return Err(self.reference_error("DisposableStack is already disposed"));
        }
        if !self.is_callable(on_dispose)? {
            return Err(self.type_error("adopt callback must be callable"));
        }
        self.disp_stack_push(cell, value, on_dispose, 1)?;
        Ok(value)
    }

    /// `DisposableStack.prototype.defer` (ECMA-262 §27.3.3.3) — registers a
    /// no-argument cleanup callable.
    pub(crate) fn disp_stack_defer(
        &mut self,
        this: Val<'gc>,
        on_dispose: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.disp_stack_cell(this)?;
        if self.disp_stack_is_disposed(cell)? {
            return Err(self.reference_error("DisposableStack is already disposed"));
        }
        if !self.is_callable(on_dispose)? {
            return Err(self.type_error("defer callback must be callable"));
        }
        self.disp_stack_push(cell, Val::undef(), on_dispose, 2)?;
        Ok(Val::undef())
    }

    /// `DisposableStack.prototype.move` (ECMA-262 §27.3.3.4) — transfers the
    /// resource list into a fresh stack and marks the source disposed, so it
    /// can never dispose the moved resources nor accept new ones.
    pub(crate) fn disp_stack_move(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.disp_stack_cell(this)?;
        if self.disp_stack_is_disposed(cell)? {
            return Err(self.reference_error("DisposableStack is already disposed"));
        }
        let proto = self.disposable_proto;
        let fresh = self.alloc_with(|token| {
            let mut cell = JsCell::blank(crate::cell::KIND_DISPOSABLE);
            cell.set_proto(token.field(proto));
            cell
        })?;
        let taken: Vec<crate::cell::MapEntry> = self
            .scope
            .mutate_cell(cell, |object, _| {
                object.set_iter_done(true);
                core::mem::take(object.extra_mut().entries_mut())
            })
            .map_err(fail_gc)?;
        self.scope
            .mutate_cell(fresh, |object, _| object.extra_mut().set_entries(taken))
            .map_err(fail_gc)?;
        Ok(Val::from_cell(fresh))
    }

    /// `DisposableStack.prototype.dispose` (ECMA-262 §27.3.3.5) — idempotent;
    /// runs the resource list in reverse registration order, chaining
    /// failures through `SuppressedError`.
    pub(crate) fn disp_stack_dispose(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.disp_stack_cell(this)?;
        if self.disp_stack_is_disposed(cell)? {
            return Ok(Val::undef());
        }
        self.scope
            .mutate_cell_payload(cell, |object| object.set_iter_done(true))
            .map_err(fail_gc)?;
        let count = self.scope.get(cell).map_err(fail_gc)?.entries_slice().len();
        let mut entries: Vec<Val<'gc>> = Vec::new();
        for index in (0..count).rev() {
            let key_val = self.map_slot(cell, index, true)?;
            if !self.is_undefined(key_val) {
                entries.push(key_val);
            }
        }
        self.scope
            .mutate_cell(cell, |object, _| {
                if let Some(extra) = object.allocated_extra_mut() {
                    extra.entries_mut().clear();
                }
            })
            .map_err(fail_gc)?;
        let mut pending: Option<Val<'gc>> = None;
        for entry_obj in entries {
            let value = self.get_str(entry_obj, "v")?;
            let method = self.get_str(entry_obj, "m")?;
            let kind_bits = self.get_str(entry_obj, "k")?;
            let kind = self.to_number(kind_bits)? as u8;
            let result = match kind {
                0 => self.call_value(method, value, &[], CallMode::Call),
                1 => self.call_value(method, Val::undef(), &[value], CallMode::Call),
                _ => self.call_value(method, Val::undef(), &[], CallMode::Call),
            };
            if let Err(fail) = result {
                match fail {
                    Fail::Throw(reason) => {
                        pending = Some(match pending {
                            None => reason,
                            Some(suppressed) => self.make_suppressed_error(
                                reason,
                                suppressed,
                                Some("An error was suppressed during disposal"),
                            )?,
                        });
                    }
                    other => return Err(other),
                }
            }
        }
        if let Some(reason) = pending {
            return Err(Fail::Throw(reason));
        }
        Ok(Val::undef())
    }

    /// `get DisposableStack.prototype.disposed` (ECMA-262 §27.3.3.6).
    pub(crate) fn disp_stack_disposed(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.disp_stack_cell(this)?;
        Ok(Val::bool(self.disp_stack_is_disposed(cell)?))
    }

    /// Shared receiver validation for `AsyncDisposableStack` methods.
    fn adisp_stack_cell(&mut self, this: Val<'gc>) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("AsyncDisposableStack method on incompatible receiver"));
        };
        if self.kind(cell)? != crate::cell::KIND_ASYNC_DISPOSABLE {
            return Err(self.type_error("AsyncDisposableStack method on incompatible receiver"));
        }
        Ok(cell)
    }

    /// `new AsyncDisposableStack()` (ECMA-262 §27.4.1.1).
    pub(crate) fn adisp_stack_ctor(
        &mut self,
        construct: bool,
        new_target: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !construct {
            return Err(
                self.type_error("AsyncDisposableStack constructor cannot be invoked without 'new'")
            );
        }
        let proto = self.async_disposable_proto;
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(crate::cell::KIND_ASYNC_DISPOSABLE);
            cell.set_proto(token.field(proto));
            cell
        })?;
        crate::native::apply_new_target(self, Val::from_cell(cell), new_target)
    }

    /// `AsyncDisposableStack.prototype.use` (ECMA-262 §27.4.3.2) — prefers
    /// `@@asyncDispose` but accepts the synchronous `@@dispose` as a valid
    /// async disposer when no async method exists.
    pub(crate) fn adisp_stack_use(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.adisp_stack_cell(this)?;
        if self.scope.get(cell).map_err(fail_gc)?.iter_done() {
            return Err(self.reference_error("AsyncDisposableStack is already disposed"));
        }
        if self.is_undefined(value) || self.is_null(value) {
            // Unlike the synchronous stack, the async one tracks null-ish
            // values: the record carries no method, but disposal still
            // performs its single await hop for it — this is what makes
            // `await using x = null` observably asynchronous (ECMA-262
            // §27.4.3.2 step 4, §27.4.3.5 Dispose needsAwait note).
            self.disp_stack_push(cell, value, Val::undef(), 3)?;
            return Ok(value);
        }
        let mut method = self.get(value, PKey::Sym(crate::native::SYM_ASYNC_DISPOSE), value)?;
        if self.is_undefined(method) {
            method = self.get(value, PKey::Sym(crate::native::SYM_DISPOSE), value)?;
        }
        if !self.is_callable(method)? {
            return Err(self.type_error("value does not expose a callable dispose method"));
        }
        self.disp_stack_push(cell, value, method, 0)?;
        Ok(value)
    }

    /// `AsyncDisposableStack.prototype.adopt` (ECMA-262 §27.4.3.1).
    pub(crate) fn adisp_stack_adopt(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
        on_dispose: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.adisp_stack_cell(this)?;
        if self.scope.get(cell).map_err(fail_gc)?.iter_done() {
            return Err(self.reference_error("AsyncDisposableStack is already disposed"));
        }
        if !self.is_callable(on_dispose)? {
            return Err(self.type_error("adopt callback must be callable"));
        }
        self.disp_stack_push(cell, value, on_dispose, 1)?;
        Ok(value)
    }

    /// `AsyncDisposableStack.prototype.defer` (ECMA-262 §27.4.3.3).
    pub(crate) fn adisp_stack_defer(
        &mut self,
        this: Val<'gc>,
        on_dispose: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.adisp_stack_cell(this)?;
        if self.scope.get(cell).map_err(fail_gc)?.iter_done() {
            return Err(self.reference_error("AsyncDisposableStack is already disposed"));
        }
        if !self.is_callable(on_dispose)? {
            return Err(self.type_error("defer callback must be callable"));
        }
        self.disp_stack_push(cell, Val::undef(), on_dispose, 2)?;
        Ok(Val::undef())
    }

    /// `AsyncDisposableStack.prototype.move` (ECMA-262 §27.4.3.4) — transfers
    /// the resource list into a fresh stack and seals the source as disposed.
    pub(crate) fn adisp_stack_move(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.adisp_stack_cell(this)?;
        if self.scope.get(cell).map_err(fail_gc)?.iter_done() {
            return Err(self.reference_error("AsyncDisposableStack is already disposed"));
        }
        let proto = self.async_disposable_proto;
        let fresh = self.alloc_with(|token| {
            let mut cell = JsCell::blank(crate::cell::KIND_ASYNC_DISPOSABLE);
            cell.set_proto(token.field(proto));
            cell
        })?;
        let taken: Vec<crate::cell::MapEntry> = self
            .scope
            .mutate_cell(cell, |object, _| {
                object.set_iter_done(true);
                core::mem::take(object.extra_mut().entries_mut())
            })
            .map_err(fail_gc)?;
        self.scope
            .mutate_cell(fresh, |object, _| object.extra_mut().set_entries(taken))
            .map_err(fail_gc)?;
        Ok(Val::from_cell(fresh))
    }

    /// `AsyncDisposableStack.prototype.disposeAsync` (ECMA-262 §27.4.3.5) —
    /// idempotent; drains in reverse order. Disposer results that are
    /// thenables flatten through the returned promise chain; failures chain
    /// through `SuppressedError` exactly like the sync counterpart.
    pub(crate) fn adisp_stack_dispose(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        // Invalid receivers never throw synchronously — disposeAsync returns
        // a promise rejected with the TypeError (ECMA-262 §27.4.3.5 step 2
        // routes through the implicit async boundary).
        let valid = this
            .cell
            .is_some_and(|cell| matches!(self.kind(cell), Ok(crate::cell::KIND_ASYNC_DISPOSABLE)));
        if !valid {
            let promise_cell = self.new_async_promise()?;
            let error = self.make_error(
                self.type_error_proto,
                "TypeError",
                "AsyncDisposableStack method on incompatible receiver",
            )?;
            self.reject_promise(promise_cell, error)?;
            return Ok(Val::from_cell(promise_cell));
        }
        let Some(cell) = this.cell else {
            return Err(host("async disposable receiver vanished"));
        };
        let promise_cell = self.new_async_promise()?;
        let promise = Val::from_cell(promise_cell);
        if self.scope.get(cell).map_err(fail_gc)?.iter_done() {
            self.resolve_promise(promise_cell, Val::undef())?;
            return Ok(promise);
        }
        self.scope
            .mutate_cell_payload(cell, |object| object.set_iter_done(true))
            .map_err(fail_gc)?;
        let count = self.scope.get(cell).map_err(fail_gc)?.entries_slice().len();
        let mut entries: Vec<Val<'gc>> = Vec::new();
        for index in (0..count).rev() {
            let key_val = self.map_slot(cell, index, true)?;
            if !self.is_undefined(key_val) {
                entries.push(key_val);
            }
        }
        self.scope
            .mutate_cell(cell, |object, _| {
                if let Some(extra) = object.allocated_extra_mut() {
                    extra.entries_mut().clear();
                }
            })
            .map_err(fail_gc)?;
        self.adisp_chain_start(&entries, promise_cell)?;
        Ok(promise)
    }

    /// `get AsyncDisposableStack.prototype.disposed` (ECMA-262 §27.4.3.6).
    pub(crate) fn adisp_stack_disposed(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.adisp_stack_cell(this)?;
        Ok(Val::bool(
            self.scope.get(cell).map_err(fail_gc)?.iter_done(),
        ))
    }

    /// Brand validation shared by the FinalizationRegistry methods.
    fn final_reg_cell(&mut self, this: Val<'gc>) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(
                self.type_error("FinalizationRegistry receiver must be a FinalizationRegistry")
            );
        };
        if self.scope.get(cell).map_err(fail_gc)?.kind() != KIND_FINALREG {
            return Err(
                self.type_error("FinalizationRegistry receiver must be a FinalizationRegistry")
            );
        }
        Ok(cell)
    }

    /// CanBeHeldWeakly (ECMA-262 §24.5.1.1 step 2): objects, plus symbols that
    /// do not live in the global symbol registry.
    fn can_be_held_weakly(&mut self, value: Val<'gc>) -> Result<bool, Fail<'gc>> {
        if self.is_object(value)? {
            return Ok(true);
        }
        if let Some(id) = self.symbol_id(value) {
            return Ok(self.symbol_key(id).is_none());
        }
        Ok(false)
    }

    /// UTF-16 code units of a string. A primitive string with unpaired
    /// surrogates answers its stored units; every other value goes through
    /// `ToString` and then `encode_utf16`.
    /// Runs `f` over the receiver's UTF-16 code units without copying them.
    ///
    /// Spec: ECMA-262 §6.1.4 — a String value is a sequence of UTF-16 code
    /// units. Strings are immutable, so a string cell caches its units on
    /// first use; repeated indexed reads, `length`, and string iteration then
    /// cost O(1) per unit instead of re-encoding the whole text. Short ASCII
    /// text is widened on the stack each time instead: that costs less than
    /// the cache, which most such strings never use twice.
    pub(crate) fn with_string_units<R>(
        &mut self,
        val: Val<'gc>,
        f: impl FnOnce(&[u16]) -> R,
    ) -> Result<R, Fail<'gc>> {
        if let Some(cell) = val.cell
            && self.kind(cell)? == KIND_STRING
        {
            let needs_cache = {
                let object = self.scope.get(cell).map_err(fail_gc)?;
                let uncached = object.code_units_slice().is_empty() && !object.text().is_empty();
                let mut widened = [0_u16; SHORT_TEXT_UNITS];
                if uncached & object.text().is_ascii()
                    && let Some(units) = widened.get_mut(..object.text().len())
                {
                    for (unit, byte) in units.iter_mut().zip(object.text().bytes()) {
                        *unit = u16::from(byte);
                    }
                    return Ok(f(units));
                }
                uncached
            };
            if needs_cache {
                let encoded: Vec<u16> = self
                    .scope
                    .get(cell)
                    .map_err(fail_gc)?
                    .text()
                    .encode_utf16()
                    .collect();
                self.scope
                    .mutate_cell_payload(cell, |object| object.extra_mut().set_code_units(encoded))
                    .map_err(fail_gc)?;
            }
            let object = self.scope.get(cell).map_err(fail_gc)?;
            return Ok(f(object.code_units_slice()));
        }
        let units: Vec<u16> = self.to_string(val)?.encode_utf16().collect();
        Ok(f(&units))
    }

    /// The UTF-16 length of the string cell `val` (ECMA-262 §6.1.4).
    pub(crate) fn string_unit_count(&mut self, val: Val<'gc>) -> Result<usize, Fail<'gc>> {
        self.with_string_units(val, <[u16]>::len)
    }

    /// One code unit of the string cell `val`, if `index` is inside it.
    pub(crate) fn string_unit(
        &mut self,
        val: Val<'gc>,
        index: u32,
    ) -> Result<Option<u16>, Fail<'gc>> {
        self.with_string_units(val, |units| units.get(value::u32_as_usize(index)).copied())
    }

    /// Whether `key` names the `length` or a code unit of the string cell `val`
    /// (ECMA-262 §10.4.3.5).
    pub(crate) fn is_string_unit_key(
        &mut self,
        val: Val<'gc>,
        key: &PKey,
    ) -> Result<bool, Fail<'gc>> {
        match key {
            PKey::Index(index) => Ok(self.string_unit(val, *index)?.is_some()),
            PKey::Str(name) => Ok(name == "length"),
            PKey::Sym(_) => Ok(false),
        }
    }

    pub(crate) fn string_units(&mut self, val: Val<'gc>) -> Result<Vec<u16>, Fail<'gc>> {
        self.with_string_units(val, <[u16]>::to_vec)
    }

    pub(crate) fn new_string(&mut self, text: &str) -> Result<Val<'gc>, Fail<'gc>> {
        self.new_string_owned(text.to_owned())
    }

    /// A primitive string that already owns its text.
    pub(crate) fn new_string_owned(&mut self, owned: String) -> Result<Val<'gc>, Fail<'gc>> {
        let proto = self.string_proto;
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_STRING);
            cell.set_extensible(false);
            cell.set_text(owned);
            cell.set_proto(token.field(proto));
            cell
        })?;
        Ok(Val::from_cell(cell))
    }

    /// A string from UTF-16 code units. Well-formed sequences store the
    /// scalar `String`; unpaired surrogates keep the units beside a lossy
    /// display copy (ECMA-262 §6.1.4).
    pub(crate) fn new_string_units(&mut self, units: &[u16]) -> Result<Val<'gc>, Fail<'gc>> {
        // Indexed reads and `charAt` make one-unit strings all the time.
        if let [unit] = units
            && let Some(character) = char::from_u32(u32::from(*unit))
        {
            return self.new_string_owned(character.into());
        }
        self.new_string_units_owned(units.to_vec())
    }

    /// [`Self::new_string_units`] taking ownership of the code units.
    pub(crate) fn new_string_units_owned(
        &mut self,
        units: Vec<u16>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let Ok(text) = String::from_utf16(&units) else {
            let proto = self.string_proto;
            let text = String::from_utf16_lossy(&units);
            let cell = self.alloc_with(|token| {
                let mut cell = JsCell::blank(KIND_STRING);
                cell.set_extensible(false);
                cell.set_text(text);
                cell.extra_mut().set_code_units(units);
                cell.set_proto(token.field(proto));
                cell
            })?;
            return Ok(Val::from_cell(cell));
        };
        self.new_string_owned(text)
    }

    pub(crate) fn new_string_box(&mut self, text: &str) -> Result<Val<'gc>, Fail<'gc>> {
        let proto = self.string_proto;
        let owned = text.to_owned();
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_STRING);
            cell.set_derived(true);
            cell.set_text(owned);
            cell.set_proto(token.field(proto));
            cell
        })?;
        Ok(Val::from_cell(cell))
    }

    /// A String wrapper around exact UTF-16 code units. Unpaired surrogates
    /// keep their units beside the lossy display copy.
    pub(crate) fn new_string_box_units(&mut self, units: &[u16]) -> Result<Val<'gc>, Fail<'gc>> {
        let Ok(text) = String::from_utf16(units) else {
            let proto = self.string_proto;
            let text = String::from_utf16_lossy(units);
            let owned = units.to_vec();
            let cell = self.alloc_with(|token| {
                let mut cell = JsCell::blank(KIND_STRING);
                cell.set_derived(true);
                cell.set_text(text);
                cell.extra_mut().set_code_units(owned);
                cell.set_proto(token.field(proto));
                cell
            })?;
            return Ok(Val::from_cell(cell));
        };
        self.new_string_box(&text)
    }

    pub(crate) fn new_number_box(&mut self, number: f64) -> Result<Val<'gc>, Fail<'gc>> {
        let proto = self.number_proto;
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_NUMBER);
            cell.set_derived(true);
            cell.set_number(number);
            cell.set_proto(token.field(proto));
            cell
        })?;
        Ok(Val::from_cell(cell))
    }

    pub(crate) fn new_bool_box(&mut self, bit: bool) -> Result<Val<'gc>, Fail<'gc>> {
        let proto = self.boolean_proto;
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_BOOL);
            cell.set_derived(true);
            cell.set_number(if bit { 1.0 } else { 0.0 });
            cell.set_proto(token.field(proto));
            cell
        })?;
        Ok(Val::from_cell(cell))
    }

    pub(crate) fn new_regexp(&mut self, pattern: &str, flags: &str) -> Result<Val<'gc>, Fail<'gc>> {
        // Compiles eagerly so the syntax error surfaces from the constructor,
        // and leaves the automaton in the cache for the exec that follows.
        if let Err(err) = self.regex_cache.get(pattern, flags) {
            return Err(self.source_error(err.is_stack_exhausted(), &err.to_string()));
        }
        let proto = self.regexp_proto;
        let pattern = pattern.to_owned();
        let flags = flags.to_owned();
        let realm = self.active_realm_global()?;
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_REGEXP);
            cell.set_proto(token.field(proto));
            cell.set_text(pattern);
            cell.extra_mut().set_flags(flags);
            cell.set_realm(token.field(realm));
            cell
        })?;
        Ok(Val::from_cell(cell))
    }

    /// A RegExp literal whose `[[OriginalSource]]` contains an unpaired
    /// surrogate. `pattern` is the compilable text (each surrogate written as
    /// its `\uXXXX` escape) and `units` are the exact source units that
    /// `RegExp.prototype.source` reports (ECMA-262 §22.2.6.13).
    pub(crate) fn new_regexp_units(
        &mut self,
        pattern: &str,
        units: &[u16],
        flags: &str,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if let Err(err) = self.regex_cache.get(pattern, flags) {
            return Err(self.source_error(err.is_stack_exhausted(), &err.to_string()));
        }
        let proto = self.regexp_proto;
        let pattern = pattern.to_owned();
        let flags = flags.to_owned();
        let units = units.to_vec();
        let realm = self.active_realm_global()?;
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_REGEXP);
            cell.set_proto(token.field(proto));
            cell.set_text(pattern);
            {
                let extra = cell.extra_mut();
                extra.set_code_units(units);
                extra.set_flags(flags);
            }
            cell.set_realm(token.field(realm));
            cell
        })?;
        Ok(Val::from_cell(cell))
    }

    pub(crate) fn mark_regexp_subclass(&mut self, re: Val<'gc>) -> Result<(), Fail<'gc>> {
        let Some(cell) = re.cell else {
            return Ok(());
        };
        self.scope
            .mutate_cell_payload(cell, |object| object.set_derived(true))
            .map_err(fail_gc)
    }

    /// Realm global of the builtin currently running, else the active frame's
    /// function, else this VM's global.
    /// The builtin is the running context only when it was entered after the
    /// current frame. A function invoked through `Function.prototype.call`
    /// keeps `call` on the native stack, but the running realm is the
    /// function's (ECMA-262 §9.3.1).
    pub(crate) fn running_callee_cell(&self) -> Option<Gc<'gc, JsCell>> {
        let frame = self.frames.last();
        let native_above = frame
            .map(|frame| self.native_callees.len() > frame.native_depth)
            .unwrap_or(!self.native_callees.is_empty());
        if native_above {
            self.native_callees
                .last()
                .copied()
                .or_else(|| frame.and_then(|frame| frame.callee.cell))
        } else {
            frame
                .and_then(|frame| frame.callee.cell)
                .or_else(|| self.native_callees.last().copied())
        }
    }

    pub(crate) fn active_realm_global(&mut self) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let Some(cell) = self.running_callee_cell() else {
            return Ok(self.global);
        };
        Ok(self.realm_global_of(cell)?.unwrap_or(self.global))
    }

    /// `GetFunctionRealm` (ECMA-262 §7.3.22) for this object model: the realm
    /// global captured on the cell, else the nearest realm-marked intrinsic
    /// prototype up the [[Prototype]] chain. A marker is only trusted when it
    /// points at a realm global, recognised by the self-referential `realm`
    /// edge every bootstrap installs — other kinds store unrelated state in
    /// `target` (proxy targets, bound targets, iterator state).
    pub(crate) fn realm_global_of(
        &mut self,
        cell: Gc<'gc, JsCell>,
    ) -> Result<Option<Gc<'gc, JsCell>>, Fail<'gc>> {
        if let Some(realm) = self
            .scope
            .read_field(cell, |object| object.realm())
            .map_err(fail_gc)?
            && self.is_realm_global(realm)?
        {
            return Ok(Some(realm));
        }
        let mut current = Some(cell);
        for _ in 0..64 {
            let Some(at) = current else {
                break;
            };
            if let Some(marker) = self
                .scope
                .read_field(at, |object| object.target())
                .map_err(fail_gc)?
                && self.is_realm_global(marker)?
            {
                return Ok(Some(marker));
            }
            current = self.proto_of(at)?;
        }
        Ok(None)
    }

    fn is_realm_global(&mut self, cell: Gc<'gc, JsCell>) -> Result<bool, Fail<'gc>> {
        Ok(self
            .scope
            .read_field(cell, |object| object.realm())
            .map_err(fail_gc)?
            == Some(cell))
    }

    /// The intrinsic in `slot` of a realm's canonical table, which hangs off
    /// the realm-global's `target` edge (built by `native::bootstrap`).
    pub(crate) fn realm_intrinsic(
        &mut self,
        global: Gc<'gc, JsCell>,
        slot: u32,
    ) -> Result<Option<Gc<'gc, JsCell>>, Fail<'gc>> {
        let Some(table) = self
            .scope
            .read_field(global, |cell| cell.target())
            .map_err(fail_gc)?
        else {
            return Ok(None);
        };
        let value = self.get_str(Val::from_cell(table), &slot.to_string())?;
        Ok(value.cell)
    }

    /// The slot of `cell` in the active realm's canonical intrinsic table,
    /// if `cell` is one of that realm's intrinsics.
    fn intrinsic_slot_of(&mut self, cell: Gc<'gc, JsCell>) -> Result<Option<u32>, Fail<'gc>> {
        for slot in 0..crate::native::REALM_INTRINSIC_SLOTS {
            if self.realm_intrinsic(self.global, slot)? == Some(cell) {
                return Ok(Some(slot));
            }
        }
        Ok(None)
    }

    /// The canonical intrinsic table of the realm `cell` belongs to, when
    /// that realm is not the active one.
    pub(crate) fn realm_slots_of(
        &mut self,
        cell: Gc<'gc, JsCell>,
    ) -> Result<Option<Gc<'gc, JsCell>>, Fail<'gc>> {
        let Some(global) = self.realm_global_of(cell)? else {
            return Ok(None);
        };
        if global == self.global {
            return Ok(None);
        }
        self.scope
            .read_field(global, |object| object.target())
            .map_err(fail_gc)
    }

    /// `GetPrototypeFromConstructor`'s cross-realm intrinsic fallback: the
    /// twin of the active realm's `proto` in the realm of `new_target`.
    /// `None` means the allocation default already is that realm's intrinsic
    /// (or the prototype is not a realm intrinsic at all).
    pub(crate) fn realm_twin_proto(
        &mut self,
        proto: Gc<'gc, JsCell>,
        new_target: Val<'gc>,
    ) -> Result<Option<Gc<'gc, JsCell>>, Fail<'gc>> {
        let Some(target_cell) = new_target.cell else {
            return Ok(None);
        };
        let Some(global) = self.realm_global_of(target_cell)? else {
            return Ok(None);
        };
        if global == self.global {
            return Ok(None);
        }
        let Some(slot) = self.intrinsic_slot_of(proto)? else {
            return Ok(None);
        };
        self.realm_intrinsic(global, slot)
    }

    fn alloc_ordinary(&mut self, proto: Gc<'gc, JsCell>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_ORDINARY);
            cell.set_proto(token.field(proto));
            cell
        })?;
        Ok(Val::from_cell(cell))
    }

    pub(crate) fn alloc_with(
        &mut self,
        construct: impl FnOnce(&ae_gc::GcBarrierToken<'gc>) -> JsCell,
    ) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        self.scope.alloc_with(construct).map_err(fail_gc)
    }

    /// A clone of the Temporal internal slots of `cell`, if it has any.
    pub(crate) fn temporal_slot(
        &self,
        cell: Gc<'gc, JsCell>,
    ) -> Result<Option<crate::temporal::TemporalSlot>, Fail<'gc>> {
        let cell_ref = self.scope.get(cell).map_err(fail_gc)?;
        Ok(cell_ref.extra().and_then(|extra| extra.temporal()).cloned())
    }

    /// The `%Temporal.X.prototype%` intrinsic of the realm `function` belongs
    /// to (GetFunctionRealm, ECMA-262 §7.3.24), falling back to the running
    /// realm. Each realm-global keeps its Temporal prototypes in a hidden
    /// list on its `home` edge, keyed by class name.
    pub(crate) fn temporal_intrinsic(
        &mut self,
        function: Val<'gc>,
        class_name: &str,
    ) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let realm = match function.cell {
            Some(cell) => self
                .scope
                .read_field(cell, |c| c.realm())
                .map_err(fail_gc)?,
            None => None,
        };
        let global = realm.unwrap_or(self.global);
        let holder = self
            .scope
            .read_field(global, |c| c.home())
            .map_err(fail_gc)?
            .ok_or_else(|| host("realm has no Temporal intrinsics"))?;
        let holder = Val::from_cell(holder);
        let proto = self.get_str(holder, class_name)?;
        proto
            .cell
            .ok_or_else(|| host("Temporal intrinsic prototype is missing"))
    }

    pub(in crate::exec) fn kind(&self, cell: Gc<'gc, JsCell>) -> Result<u8, Fail<'gc>> {
        Ok(self.scope.get(cell).map_err(fail_gc)?.kind())
    }

    pub(in crate::exec) fn flags(&self, cell: Gc<'gc, JsCell>) -> Result<(bool, bool), Fail<'gc>> {
        let cell_ref = self.scope.get(cell).map_err(fail_gc)?;
        Ok((cell_ref.derived(), cell_ref.extensible()))
    }

    pub(in crate::exec) fn proto_of(
        &self,
        cell: Gc<'gc, JsCell>,
    ) -> Result<Option<Gc<'gc, JsCell>>, Fail<'gc>> {
        self.scope
            .read_field(cell, |object| object.proto())
            .map_err(fail_gc)
    }

    fn read_edge(
        &self,
        owner: Gc<'gc, JsCell>,
        imm: u64,
        raw: u32,
        selector: impl for<'a> Fn(&'a JsCell) -> &'a ae_gc::GcField<JsCell>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if raw == 0 {
            return Ok(Val::bits(imm));
        }
        match self.scope.read_field(owner, selector).map_err(fail_gc)? {
            Some(cell) => Ok(Val::from_cell(cell)),
            None => Ok(Val::bits(imm)),
        }
    }

    /// The compiled function behind `id` in the running program.
    pub(super) fn byte_func(&self, id: u32) -> Result<&ae_js_bytecode::ByteFunc, Fail<'gc>> {
        self.program
            .functions
            .get(value::u32_as_usize(id))
            .ok_or_else(|| host("bad function"))
    }

    /// The fixed-size facts about a function that every call needs. Its name,
    /// source text, and parameter lists stay in the program: read them through
    /// [`Self::byte_func`] where they are used.
    pub(super) fn meta(&self, id: u32) -> Result<Meta, Fail<'gc>> {
        let func = self.byte_func(id)?;
        Ok(Meta {
            length: func.length,
            registers: func.registers,
            strict: func.strict,
            arrow: func.arrow,
            new_target: func.new_target,
            derived: func.derived,
            class_ctor: func.class_ctor,
            construct: func.construct,
            script: func.script,
            is_async: func.is_async,
            is_generator: func.is_generator,
            no_arguments: func.no_arguments,
            non_simple_params: func.non_simple_params,
        })
    }

    pub(crate) fn fetch(&mut self) -> Result<Option<ae_js_bytecode::Op>, Fail<'gc>> {
        let (func, pc) = {
            let frame = self.frames.last().ok_or_else(|| host("no frame"))?;
            (frame.func, frame.pc)
        };
        let op = self
            .program
            .functions
            .get(value::u32_as_usize(func))
            .and_then(|item| item.ops.get(pc))
            .copied();
        if op.is_some() {
            self.frames.last_mut().ok_or_else(|| host("no frame"))?.pc = pc.saturating_add(1);
        }
        Ok(op)
    }

    pub(crate) fn read_reg(&self, reg: u32) -> Result<Val<'gc>, Fail<'gc>> {
        let frame = self.frames.last().ok_or_else(|| host("no frame"))?;
        frame.regs.get(reg).ok_or_else(|| host("bad register"))
    }

    pub(crate) fn write_reg(&mut self, reg: u32, value: Val<'gc>) -> Result<(), Fail<'gc>> {
        let frame = self.frames.last_mut().ok_or_else(|| host("no frame"))?;
        frame.regs.set(reg, value).map_err(|_| host("bad register"))
    }

    pub(crate) fn const_str(&self, idx: u32) -> Result<String, Fail<'gc>> {
        match self.program.constants.get(value::u32_as_usize(idx)) {
            Some(ae_js_bytecode::Constant::String(text)) => Ok(text.clone()),
            Some(ae_js_bytecode::Constant::Wtf16(units)) => Ok(String::from_utf16_lossy(units)),
            _ => Err(host("bad string constant")),
        }
    }

    /// Runs `body` with the constant-pool string `idx` borrowed from the
    /// program. The program is shared through an `Rc` so the borrow does not
    /// alias `&mut self` and identifier opcodes do not clone a `String` on
    /// every execution.
    pub(crate) fn with_const_str<T>(
        &mut self,
        idx: u32,
        body: impl FnOnce(&mut Self, &str) -> Result<T, Fail<'gc>>,
    ) -> Result<T, Fail<'gc>> {
        let program = std::rc::Rc::clone(&self.program);
        match program.constants.get(value::u32_as_usize(idx)) {
            Some(ae_js_bytecode::Constant::String(text)) => body(self, text),
            Some(ae_js_bytecode::Constant::Wtf16(units)) => {
                let text = String::from_utf16_lossy(units);
                body(self, &text)
            }
            _ => Err(host("bad string constant")),
        }
    }

    pub(crate) fn const_units(&self, idx: u32) -> Result<Vec<u16>, Fail<'gc>> {
        match self.program.constants.get(value::u32_as_usize(idx)) {
            Some(ae_js_bytecode::Constant::Wtf16(units)) => Ok(units.clone()),
            _ => Err(host("bad code-unit constant")),
        }
    }

    pub(crate) fn frame_strict(&self) -> bool {
        self.frames.last().is_some_and(|frame| frame.strict)
    }

    /// `get Function.prototype.caller` — the legacy live-caller accessor.
    /// Strict, arrow, class, async, generator, bound, and builtin receivers
    /// throw, as does any receiver that is not a function at all. A sloppy
    /// bytecode receiver resolves to the deepest active invocation of itself
    /// and answers the function object executing in the invoking frame; a
    /// strict invoker throws instead, and any non-function invoker (script,
    /// eval, or native boundary) reads as `null` (test262 `features: caller`
    /// semantics, mirroring engine consensus).
    pub(crate) fn function_caller_get(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let mut restricted = false;
        let mut answer = Val::null();
        let mut decided = false;
        if let Some(cell) = this.cell {
            let (kind, strict, arrow, class_ctor, native_id, func_id) = {
                let cell_ref = self.scope.get(cell).map_err(fail_gc)?;
                (
                    cell_ref.kind(),
                    cell_ref.strict(),
                    cell_ref.arrow(),
                    cell_ref.class_ctor(),
                    cell_ref.native_id(),
                    cell_ref.func_id(),
                )
            };
            if kind != KIND_FUNCTION || strict || arrow || class_ctor || native_id != 0 {
                restricted = true;
            } else {
                let meta = self.meta(func_id)?;
                if meta.is_generator || meta.is_async {
                    restricted = true;
                }
            }
            if !restricted {
                for index in (0..self.frames.len()).rev() {
                    if !self.frames[index].callee.same_object(this) {
                        continue;
                    }
                    decided = true;
                    if index == 0 {
                        break;
                    }
                    let invoker_strict_frame = self.frames[index - 1].strict;
                    let invoker_callee = self.frames[index - 1].callee;
                    if let Some(invoker_cell) = invoker_callee.cell {
                        let (invoker_kind, invoker_strict, invoker_native) = {
                            let cell_ref = self.scope.get(invoker_cell).map_err(fail_gc)?;
                            (cell_ref.kind(), cell_ref.strict(), cell_ref.native_id())
                        };
                        if invoker_kind == KIND_FUNCTION {
                            if invoker_strict_frame && invoker_strict {
                                restricted = true;
                            } else if invoker_native == 0 {
                                answer = invoker_callee;
                            }
                        }
                    }
                    break;
                }
            }
        } else {
            restricted = true;
        }
        let _ = decided;
        if restricted {
            return Err(self.type_error("'caller' and 'arguments' are restricted"));
        }
        Ok(answer)
    }

    pub(crate) fn current_this(&mut self) -> Result<Val<'gc>, Fail<'gc>> {
        let caller_index = self
            .frames
            .len()
            .checked_sub(1)
            .ok_or_else(|| host("no frame"))?;
        let owner_index = self.this_owner_index(caller_index);
        self.bound_this(owner_index)?.ok_or_else(|| {
            self.reference_error("Must call super constructor before accessing 'this'")
        })
    }

    /// Spec: ECMA-262 §9.1.1.3.4, GetThisBinding. A constructor that
    /// captured `this` before super() shares a traced record with its arrows.
    fn bound_this(&self, owner_index: usize) -> Result<Option<Val<'gc>>, Fail<'gc>> {
        let frame = self
            .frames
            .get(owner_index)
            .ok_or_else(|| host("missing this owner frame"))?;
        if !frame.this_uninit {
            return Ok(Some(Val {
                bits: frame.this_bits,
                cell: frame.this_cell,
            }));
        }
        let Some(record) = frame.this_cell else {
            return Ok(None);
        };
        Ok(self
            .scope
            .read_field(record, JsCell::captured_this_field)
            .map_err(fail_gc)?
            .map(Val::from_cell))
    }

    pub(crate) fn frame_new_target(&self) -> Result<Val<'gc>, Fail<'gc>> {
        Ok(self
            .frames
            .last()
            .ok_or_else(|| host("no frame"))?
            .new_target)
    }

    pub(crate) fn frame_args(&self) -> Result<Vec<Val<'gc>>, Fail<'gc>> {
        Ok(self
            .frames
            .last()
            .ok_or_else(|| host("no frame"))?
            .args
            .clone())
    }

    pub(crate) fn jump(&mut self, pc: u32) -> Result<(), Fail<'gc>> {
        let frame = self.frames.last_mut().ok_or_else(|| host("no frame"))?;
        let from = frame.pc;
        frame.pc = usize::try_from(pc).unwrap_or(usize::MAX);
        self.jit_after_jump(from, pc)?;
        // Host-driven minor-GC safepoint on loop backedges (SPEC.md §9).
        // One long eval runs in one mutator epoch, so without an in-eval
        // scavenge the nursery pins every dead string until the eval returns
        // and Trusted Space mark slots exhaust (`requesting 8 bytes`).
        if usize::try_from(pc).unwrap_or(usize::MAX) < from {
            self.check_interrupt()?;
            self.safepoint_poll()?;
        }
        Ok(())
    }

    pub(super) fn try_info(&self, index: usize) -> Result<TryView, Fail<'gc>> {
        let frame = self.frames.last().ok_or_else(|| host("no frame"))?;
        let rec = frame.tries.get(index).ok_or_else(|| host("bad try"))?;
        Ok(TryView {
            start_pc: rec.start_pc,
            catch_pc: rec.catch_pc,
            finally_pc: rec.finally_pc,
            end_pc: rec.end_pc,
            env_len: rec.env_len,
            arg_len: rec.arg_len,
            mark_len: rec.mark_len,
            phase: rec.phase,
        })
    }

    pub(super) fn set_phase(&mut self, index: usize, phase: Phase) -> Result<(), Fail<'gc>> {
        let frame = self.frames.last_mut().ok_or_else(|| host("no frame"))?;
        frame
            .tries
            .get_mut(index)
            .ok_or_else(|| host("bad try"))?
            .phase = phase;
        Ok(())
    }

    pub(super) fn set_pending(&mut self, pending: Pending<'gc>) -> Result<(), Fail<'gc>> {
        self.frames
            .last_mut()
            .ok_or_else(|| host("no frame"))?
            .pending = pending;
        Ok(())
    }

    /// Restores the shared argument stack and mark stack to the depths a
    /// `Try` instruction recorded. An exception thrown between `ArgMark` and
    /// the call that consumes it (an unresolvable callee name, a throwing
    /// argument expression) leaves the pushed values and the mark behind;
    /// without this restore the next call in the region drains them as its
    /// own leading arguments.
    pub(crate) fn restore_args(
        &mut self,
        arg_len: usize,
        mark_len: usize,
    ) -> Result<(), Fail<'gc>> {
        let (arg_floor, mark_floor) = self
            .frames
            .last()
            .map(|frame| (frame.arg_base, frame.mark_base))
            .unwrap_or((0, 0));
        let arg_len = arg_len.max(arg_floor);
        let mark_len = mark_len.max(mark_floor);
        if arg_len > self.arg_stack.len() || mark_len > self.marks.len() {
            return Err(host("argument stack length is ahead of the stack"));
        }
        self.arg_stack.truncate(arg_len);
        self.marks.truncate(mark_len);
        Ok(())
    }

    pub(crate) fn restore_env(&mut self, len: usize) -> Result<(), Fail<'gc>> {
        let floor = self
            .frames
            .last()
            .map(|frame| frame.entry_envs)
            .unwrap_or(0);
        let len = len.max(floor);
        if len > self.envs.len() {
            return Err(host("environment length is ahead of the stack"));
        }
        self.envs.truncate(len);
        Ok(())
    }

    pub(crate) fn when(&mut self, value: Val<'gc>, when: u8) -> Result<bool, Fail<'gc>> {
        Ok(match when {
            WHEN_FALSY => !self.to_boolean(value)?,
            WHEN_TRUTHY => self.to_boolean(value)?,
            WHEN_NULLISH => self.is_nullish(value),
            WHEN_NOT_NULLISH => !self.is_nullish(value),
            WHEN_UNDEF => self.is_undefined(value),
            WHEN_DEF => !self.is_undefined(value),
            _ => false,
        })
    }
}
