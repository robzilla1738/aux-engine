//! `DOMException` inside the interpreter.
//!
//! Spec: WHATWG Web IDL §4.4 (`DOMException`) and §3.14.1 (JavaScript custom
//! bindings). A `DOMException` is an error object with two internal slots,
//! `name` and `message`, whose prototype inherits `Error.prototype` so
//! `instanceof Error` and the inherited `stack` accessor keep working. The
//! `code` getter derives the legacy numeric value from `name`; the same table
//! installs the 25 legacy constants on the interface object and its prototype.
//!
//! The prototype is rooted at [`crate::native::DOM_EXCEPTION_PROTO_ROOT`] and
//! created by [`crate::native::install_dom`] with the document's platform
//! objects. Every engine-thrown DOM exception ([`super::dom::Interp::dom_exception`])
//! mints through [`Interp::dom_exception_value`], so `signal.reason instanceof
//! DOMException` holds for the default `AbortError` and `TimeoutError` reasons
//! exactly as it does for a host error.

use ae_gc::{Gc, GcError};

use super::exec_run::fail_gc;
use super::{Fail, Interp, PKey, Val, host};
use crate::cell::{JsCell, KIND_ERROR};
use crate::native::{DOM_EXCEPTION_LEGACY_CODES, DOM_EXCEPTION_PROTO_ROOT, apply_new_target};

/// Brand in [`JsCell::primitive_id`] for a `DOMException` instance. The brand
/// separates the interface's accessors from a plain `Error` object, whose
/// prototype chain does not contain `DOMException.prototype`.
pub(crate) const DOM_EXCEPTION_BRAND: u32 = 0x00de_0001;

impl<'gc> Interp<'gc> {
    /// The receiver as a `DOMException`, with the Web IDL brand check.
    fn dom_exception_cell(&mut self, this: Val<'gc>) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        let object = self.scope.get(cell).map_err(fail_gc)?;
        if object.kind != KIND_ERROR || object.primitive_id != DOM_EXCEPTION_BRAND {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(cell)
    }

    /// `new DOMException(message, name)`.
    ///
    /// Spec: WHATWG Web IDL §4.4. Both arguments are optional and default when
    /// `undefined`; the constructor only installs the two internal slots.
    pub(crate) fn dom_exception_constructor(
        &mut self,
        message: Val<'gc>,
        name: Val<'gc>,
        new_target: Val<'gc>,
        construct: bool,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !construct {
            return Err(self.type_error("Constructor DOMException requires 'new'"));
        }
        let message = if arg_count >= 1 && !self.is_undefined(message) {
            self.to_string(message)?
        } else {
            String::new()
        };
        let name = if arg_count >= 2 && !self.is_undefined(name) {
            self.to_string(name)?
        } else {
            "Error".to_owned()
        };
        let proto = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_EXCEPTION_PROTO_ROOT)
            .map_err(fail_gc)?;
        let instance = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_ERROR);
            cell.proto = token.field(proto);
            // The `iter_done` bit is the error-data brand the inherited stack
            // accessor reads; `primitive_id` is the DOMException brand.
            cell.iter_done = true;
            cell.primitive_id = DOM_EXCEPTION_BRAND;
            name.clone_into(&mut cell.name);
            message.clone_into(&mut cell.text);
            cell
        })?;
        apply_new_target(self, Val::from_cell(instance), new_target)
    }

    /// `DOMException.prototype.name`.
    pub(crate) fn dom_exception_name(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.dom_exception_cell(this)?;
        let name = self.scope.get(cell).map_err(fail_gc)?.name.clone();
        self.new_string(&name)
    }

    /// `DOMException.prototype.message`.
    pub(crate) fn dom_exception_message(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.dom_exception_cell(this)?;
        let message = self.scope.get(cell).map_err(fail_gc)?.text.clone();
        self.new_string(&message)
    }

    /// `DOMException.prototype.code`: the legacy numeric code for the name, or
    /// `0` when the name is not in the table (WHATWG Web IDL §4.4).
    pub(crate) fn dom_exception_code(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.dom_exception_cell(this)?;
        let name = self.scope.get(cell).map_err(fail_gc)?.name.clone();
        let code = DOM_EXCEPTION_LEGACY_CODES
            .iter()
            .find_map(|(known, code)| (*known == name).then_some(f64::from(*code)))
            .unwrap_or(0.0);
        Ok(Val::number(code))
    }

    /// A fresh `DOMException` value for an engine-thrown DOM error.
    ///
    /// This is the single minting path behind [`super::dom::Interp::dom_exception`]
    /// and the abort reasons. A realm without the DOM prototype (no
    /// `install_dom`) keeps the pre-interface shape: an `Error`-prototyped
    /// object with own `name` and `message` data properties.
    pub(crate) fn dom_exception_value(
        &mut self,
        name: &str,
        message: &str,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let proto = match self
            .scope
            .handle_from_named_root::<JsCell>(DOM_EXCEPTION_PROTO_ROOT)
        {
            Ok(proto) => proto,
            Err(GcError::InvalidRoot) => {
                // No DOM is installed in this realm, so there is no
                // DOMException prototype to inherit from.
                let value = self.make_error(self.error_proto, name, message)?;
                if let Some(cell) = value.cell {
                    let name_value = self.new_string(name)?;
                    self.def_val(
                        cell,
                        &PKey::Str("name".to_owned()),
                        name_value,
                        true,
                        false,
                        true,
                    )?;
                }
                return Ok(value);
            }
            Err(error) => return Err(host(error.to_string())),
        };
        let instance = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_ERROR);
            cell.proto = token.field(proto);
            cell.iter_done = true;
            cell.primitive_id = DOM_EXCEPTION_BRAND;
            name.clone_into(&mut cell.name);
            message.clone_into(&mut cell.text);
            cell
        })?;
        Ok(Val::from_cell(instance))
    }
}
