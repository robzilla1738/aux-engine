//! HTML constraint validation: the `ValidityState` interface and the
//! validation members shared by form-associated elements.
//!
//! Spec: WHATWG HTML §4.10.21 (`ValidityState`, `willValidate`, `validity`,
//! `validationMessage`, `checkValidity`, `reportValidity`, `setCustomValidity`)
//! and §4.10.21.1 (the ten orthogonal validity flags). The host owns control
//! state and computes validity; this bridge owns the live `ValidityState`
//! platform object, Web IDL receiver brand checks, and argument conversion.

use ae_gc::{Gc, GcError, GcScope};

use super::dom::HTML_NAMESPACE_URI;
use super::exec_run::fail_gc;
use super::{Fail, Interp, PKey, Val, host};
use crate::ControlValidity;
use crate::cell::{JsCell, KIND_DOM_VALIDITY_STATE};
use crate::native::{
    Method, def_brand, def_dom_attribute, def_gc, def_interface, install_enumerable, ordinary,
    set_proto,
};

/// `ValidityState.valueMissing`.
pub(crate) const N_DOM_VALIDITY_VALUE_MISSING: u32 = 5051;
/// `ValidityState.typeMismatch`.
pub(crate) const N_DOM_VALIDITY_TYPE_MISMATCH: u32 = 5052;
/// `ValidityState.patternMismatch`.
pub(crate) const N_DOM_VALIDITY_PATTERN_MISMATCH: u32 = 5053;
/// `ValidityState.tooLong`.
pub(crate) const N_DOM_VALIDITY_TOO_LONG: u32 = 5054;
/// `ValidityState.tooShort`.
pub(crate) const N_DOM_VALIDITY_TOO_SHORT: u32 = 5055;
/// `ValidityState.rangeUnderflow`.
pub(crate) const N_DOM_VALIDITY_RANGE_UNDERFLOW: u32 = 5056;
/// `ValidityState.rangeOverflow`.
pub(crate) const N_DOM_VALIDITY_RANGE_OVERFLOW: u32 = 5057;
/// `ValidityState.stepMismatch`.
pub(crate) const N_DOM_VALIDITY_STEP_MISMATCH: u32 = 5058;
/// `ValidityState.badInput`.
pub(crate) const N_DOM_VALIDITY_BAD_INPUT: u32 = 5059;
/// `ValidityState.customError`.
pub(crate) const N_DOM_VALIDITY_CUSTOM_ERROR: u32 = 5060;
/// `ValidityState.valid`.
pub(crate) const N_DOM_VALIDITY_VALID: u32 = 5061;
/// Form-associated `willValidate`.
pub(crate) const N_DOM_CONTROL_WILL_VALIDATE: u32 = 5062;
/// Form-associated `validity`.
pub(crate) const N_DOM_CONTROL_VALIDITY: u32 = 5063;
/// Form-associated `validationMessage`.
pub(crate) const N_DOM_CONTROL_VALIDATION_MESSAGE: u32 = 5064;
/// Form-associated `checkValidity()`.
pub(crate) const N_DOM_CONTROL_CHECK_VALIDITY: u32 = 5065;
/// Form-associated `reportValidity()`.
pub(crate) const N_DOM_CONTROL_REPORT_VALIDITY: u32 = 5066;
/// Form-associated `setCustomValidity(error)`.
pub(crate) const N_DOM_CONTROL_SET_CUSTOM_VALIDITY: u32 = 5067;

const KEY_VALIDITY_PROTO: &str = "validityState.proto";

/// Interfaces whose prototype carries the constraint validation members.
pub(crate) const VALIDATION_INTERFACES: [&str; 7] = [
    "HTMLInputElement",
    "HTMLTextAreaElement",
    "HTMLSelectElement",
    "HTMLButtonElement",
    "HTMLFieldSetElement",
    "HTMLOutputElement",
    "HTMLObjectElement",
];

pub(crate) fn owns(id: u32) -> bool {
    (N_DOM_VALIDITY_VALUE_MISSING..=N_DOM_CONTROL_SET_CUSTOM_VALIDITY).contains(&id)
}

/// Installs the `ValidityState` interface and its live attribute getters.
pub(crate) fn install<'gc>(
    scope: &mut GcScope<'gc>,
    global: Gc<'gc, JsCell>,
    cache: Gc<'gc, JsCell>,
    object_proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
) -> Result<(), GcError> {
    let proto = ordinary(scope)?;
    set_proto(scope, proto, object_proto)?;
    def_brand(scope, proto, string_proto, "ValidityState")?;
    for (name, id) in [
        ("valueMissing", N_DOM_VALIDITY_VALUE_MISSING),
        ("typeMismatch", N_DOM_VALIDITY_TYPE_MISMATCH),
        ("patternMismatch", N_DOM_VALIDITY_PATTERN_MISMATCH),
        ("tooLong", N_DOM_VALIDITY_TOO_LONG),
        ("tooShort", N_DOM_VALIDITY_TOO_SHORT),
        ("rangeUnderflow", N_DOM_VALIDITY_RANGE_UNDERFLOW),
        ("rangeOverflow", N_DOM_VALIDITY_RANGE_OVERFLOW),
        ("stepMismatch", N_DOM_VALIDITY_STEP_MISMATCH),
        ("badInput", N_DOM_VALIDITY_BAD_INPUT),
        ("customError", N_DOM_VALIDITY_CUSTOM_ERROR),
        ("valid", N_DOM_VALIDITY_VALID),
    ] {
        def_dom_attribute(scope, proto, name, id, function_proto)?;
    }
    let ctor = def_interface(scope, "ValidityState", proto, function_proto, None)?;
    def_gc(scope, cache, KEY_VALIDITY_PROTO, proto, false, false, false)?;
    def_gc(scope, global, "ValidityState", ctor, true, false, true)?;
    Ok(())
}

/// Installs the shared constraint-validation members on one interface prototype.
pub(crate) fn install_members<'gc>(
    scope: &mut GcScope<'gc>,
    proto: Gc<'gc, JsCell>,
    object_proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
) -> Result<(), GcError> {
    def_dom_attribute(
        scope,
        proto,
        "willValidate",
        N_DOM_CONTROL_WILL_VALIDATE,
        function_proto,
    )?;
    def_dom_attribute(
        scope,
        proto,
        "validity",
        N_DOM_CONTROL_VALIDITY,
        function_proto,
    )?;
    def_dom_attribute(
        scope,
        proto,
        "validationMessage",
        N_DOM_CONTROL_VALIDATION_MESSAGE,
        function_proto,
    )?;
    install_enumerable(
        scope,
        proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "checkValidity",
                id: N_DOM_CONTROL_CHECK_VALIDITY,
                length: 0,
            },
            Method {
                name: "reportValidity",
                id: N_DOM_CONTROL_REPORT_VALIDITY,
                length: 0,
            },
            Method {
                name: "setCustomValidity",
                id: N_DOM_CONTROL_SET_CUSTOM_VALIDITY,
                length: 1,
            },
        ],
    )?;
    Ok(())
}

/// Dispatches the validation natives.
pub(crate) fn call<'gc>(
    vm: &mut Interp<'gc>,
    id: u32,
    this: Val<'gc>,
    args: &[Val<'gc>],
) -> Result<Val<'gc>, Fail<'gc>> {
    let arg = |index: usize| args.get(index).copied().unwrap_or_else(Val::undef);
    match id {
        N_DOM_VALIDITY_VALUE_MISSING..=N_DOM_VALIDITY_VALID => {
            vm.validity_state_attribute(this, id)
        }
        N_DOM_CONTROL_WILL_VALIDATE => vm.control_will_validate(this),
        N_DOM_CONTROL_VALIDITY => vm.control_validity(this),
        N_DOM_CONTROL_VALIDATION_MESSAGE => vm.control_validation_message(this),
        N_DOM_CONTROL_CHECK_VALIDITY => vm.control_check_validity(this),
        N_DOM_CONTROL_REPORT_VALIDITY => vm.control_report_validity(this),
        N_DOM_CONTROL_SET_CUSTOM_VALIDITY => vm.control_set_custom_validity(this, arg(0)),
        _ => Err(host("unknown validation native id")),
    }
}

impl<'gc> Interp<'gc> {
    fn validity_proto(&mut self) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let cache = self.dom_cache_value()?;
        let proto = self.get_str(cache, KEY_VALIDITY_PROTO)?;
        proto
            .cell
            .ok_or_else(|| host("ValidityState lost its prototype"))
    }

    /// A Web IDL receiver brand check for the validation-capable HTML elements.
    fn validation_receiver(&mut self, this: Val<'gc>) -> Result<(u64, String), Fail<'gc>> {
        if this.cell.is_none() {
            return Err(self.type_error("Illegal invocation"));
        }
        let handle = self.dom_handle(this)?;
        let node_type = self.dom_host_call(|host| host.node_type(handle))?;
        if node_type != 1 {
            return Err(self.type_error("Illegal invocation"));
        }
        let namespace = self.dom_host_call(|host| host.namespace_uri(handle))?;
        if namespace.as_deref() != Some(HTML_NAMESPACE_URI) {
            return Err(self.type_error("Illegal invocation"));
        }
        let local_name = self.dom_host_call(|host| host.local_name(handle))?;
        if !matches!(
            local_name.as_str(),
            "input" | "textarea" | "select" | "button" | "fieldset" | "output" | "object"
        ) {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok((handle, local_name))
    }

    fn validity_state_control(&mut self, this: Val<'gc>) -> Result<u64, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.kind(cell)? != KIND_DOM_VALIDITY_STATE {
            return Err(self.type_error("Illegal invocation"));
        }
        let text = self.scope.get(cell).map_err(fail_gc)?.text().to_owned();
        text.parse::<u64>()
            .map_err(|_| host("ValidityState holds a corrupt control handle"))
    }

    fn validity_flags(&mut self, control: u64) -> Result<ControlValidity, Fail<'gc>> {
        self.dom_host_call(|host| host.control_validity(control))
    }

    fn validity_state_attribute(&mut self, this: Val<'gc>, id: u32) -> Result<Val<'gc>, Fail<'gc>> {
        let control = self.validity_state_control(this)?;
        let flags = self.validity_flags(control)?;
        let value = match id {
            N_DOM_VALIDITY_VALUE_MISSING => flags.value_missing,
            N_DOM_VALIDITY_TYPE_MISMATCH => flags.type_mismatch,
            N_DOM_VALIDITY_PATTERN_MISMATCH => flags.pattern_mismatch,
            N_DOM_VALIDITY_TOO_LONG => flags.too_long,
            N_DOM_VALIDITY_TOO_SHORT => flags.too_short,
            N_DOM_VALIDITY_RANGE_UNDERFLOW => flags.range_underflow,
            N_DOM_VALIDITY_RANGE_OVERFLOW => flags.range_overflow,
            N_DOM_VALIDITY_STEP_MISMATCH => flags.step_mismatch,
            N_DOM_VALIDITY_BAD_INPUT => flags.bad_input,
            N_DOM_VALIDITY_CUSTOM_ERROR => flags.custom_error,
            N_DOM_VALIDITY_VALID => flags.valid(),
            _ => return Err(host("unknown ValidityState attribute id")),
        };
        Ok(Val::bool(value))
    }

    /// `control.willValidate`.
    fn control_will_validate(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let (handle, _) = self.validation_receiver(this)?;
        let will_validate = self.dom_host_call(|host| host.control_will_validate(handle))?;
        Ok(Val::bool(will_validate))
    }

    /// `control.validity`: one live `ValidityState` per control.
    fn control_validity(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let (handle, _) = self.validation_receiver(this)?;
        let cache = self.dom_cache_value()?;
        let key = format!("validity{handle}");
        let cached = self.get_str(cache, &key)?;
        if !self.is_undefined(cached) {
            return Ok(cached);
        }
        let cache_cell = cache
            .cell
            .ok_or_else(|| host("DOM cache is not an object"))?;
        let proto = self.validity_proto()?;
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_DOM_VALIDITY_STATE);
            cell.set_proto(token.field(proto));
            cell.set_text(handle.to_string());
            cell
        })?;
        let value = Val::from_cell(cell);
        self.def_val(
            cache_cell,
            &PKey::Str(key.into()),
            value,
            true,
            false,
            false,
        )?;
        Ok(value)
    }

    /// `control.validationMessage`.
    fn control_validation_message(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let (handle, _) = self.validation_receiver(this)?;
        let message = self.dom_host_call(|host| host.control_validation_message(handle))?;
        self.new_string(&message)
    }

    /// Fires one cancelable, non-bubbling `invalid` event at a control that
    /// failed constraint validation (WHATWG HTML §4.10.21.3).
    fn validation_dispatch_invalid(&mut self, handle: u64) -> Result<(), Fail<'gc>> {
        let init = self.new_object()?;
        self.set_str(init, "bubbles", Val::bool(false), false)?;
        self.set_str(init, "cancelable", Val::bool(true), false)?;
        let type_arg = self.new_string("invalid")?;
        let event =
            self.dom_event_constructor(type_arg, init, Val::undef(), true, false, false, 1)?;
        let target = self.dom_wrap(handle)?;
        self.dom_dispatch_event(target, event, 1)?;
        Ok(())
    }

    /// `control.checkValidity()`.
    fn control_check_validity(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let (handle, local_name) = self.validation_receiver(this)?;
        if local_name == "object" {
            return Ok(Val::bool(true));
        }
        let flags = self.validity_flags(handle)?;
        if !flags.valid() {
            self.validation_dispatch_invalid(handle)?;
            return Ok(Val::bool(false));
        }
        Ok(Val::bool(true))
    }

    /// `control.reportValidity()`.
    fn control_report_validity(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let (handle, local_name) = self.validation_receiver(this)?;
        if local_name == "object" {
            return Ok(Val::bool(true));
        }
        let flags = self.validity_flags(handle)?;
        if !flags.valid() {
            self.validation_dispatch_invalid(handle)?;
            return Ok(Val::bool(false));
        }
        Ok(Val::bool(true))
    }

    /// `control.setCustomValidity(error)`.
    fn control_set_custom_validity(
        &mut self,
        this: Val<'gc>,
        error: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let (handle, local_name) = self.validation_receiver(this)?;
        let message = self.to_string(error)?;
        if local_name != "object" {
            self.dom_host_call(|host| host.set_control_validity(handle, &message))?;
        }
        Ok(Val::undef())
    }
}
