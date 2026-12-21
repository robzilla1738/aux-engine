//! `HTMLDialogElement` methods and `returnValue` / `closedBy` members.
//!
//! Spec: WHATWG HTML §4.11 (the `dialog` element): `show()`, `showModal()`,
//! `close(returnValue)`, `requestClose(returnValue)`, `returnValue`, and the
//! `closedBy` member (computed from the `closedby` content attribute and the
//! dialog's modal state). The algorithm and top-layer/close-watcher state live
//! in `ae-dom::dialog`; this module owns the Web IDL brand checks, optional
//! argument conversion, and error translation through the DOM host.

use ae_gc::{Gc, GcError, GcScope};

use super::dom::HTML_NAMESPACE_URI;
use super::{Fail, Interp, Val, host};
use crate::cell::JsCell;
use crate::native::{Method, def_dom_accessor, install_enumerable};

pub(crate) const N_DIALOG_RETURN_VALUE: u32 = 5230;
pub(crate) const N_DIALOG_RETURN_VALUE_SET: u32 = 5231;
pub(crate) const N_DIALOG_CLOSED_BY: u32 = 5232;
pub(crate) const N_DIALOG_CLOSED_BY_SET: u32 = 5233;
pub(crate) const N_DIALOG_SHOW: u32 = 5234;
pub(crate) const N_DIALOG_SHOW_MODAL: u32 = 5235;
pub(crate) const N_DIALOG_CLOSE: u32 = 5236;
pub(crate) const N_DIALOG_REQUEST_CLOSE: u32 = 5237;

/// Whether `id` belongs to the `HTMLDialogElement` natives.
pub(crate) fn owns(id: u32) -> bool {
    (N_DIALOG_RETURN_VALUE..=N_DIALOG_REQUEST_CLOSE).contains(&id)
}

/// Dispatches the dialog native calls.
pub(crate) fn call<'gc>(
    vm: &mut Interp<'gc>,
    id: u32,
    this: Val<'gc>,
    args: &[Val<'gc>],
) -> Result<Val<'gc>, Fail<'gc>> {
    let arg = |index: usize| args.get(index).copied().unwrap_or_else(Val::undef);
    match id {
        N_DIALOG_RETURN_VALUE => vm.dialog_return_value(this),
        N_DIALOG_RETURN_VALUE_SET => vm.set_dialog_return_value(this, arg(0)),
        N_DIALOG_CLOSED_BY => vm.dialog_closed_by(this),
        N_DIALOG_CLOSED_BY_SET => vm.set_dialog_closed_by(this, arg(0)),
        N_DIALOG_SHOW => vm.dialog_show(this),
        N_DIALOG_SHOW_MODAL => vm.dialog_show_modal(this),
        N_DIALOG_CLOSE => vm.dialog_close(this, args),
        N_DIALOG_REQUEST_CLOSE => vm.dialog_request_close(this, args),
        _ => Err(host("unknown HTMLDialogElement native id")),
    }
}

/// Installs the `HTMLDialogElement` prototype members beyond `open`.
pub(crate) fn install<'gc>(
    scope: &mut GcScope<'gc>,
    proto: Gc<'gc, JsCell>,
    object_proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
) -> Result<(), GcError> {
    def_dom_accessor(
        scope,
        proto,
        "returnValue",
        N_DIALOG_RETURN_VALUE,
        Some(N_DIALOG_RETURN_VALUE_SET),
        function_proto,
    )?;
    def_dom_accessor(
        scope,
        proto,
        "closedBy",
        N_DIALOG_CLOSED_BY,
        Some(N_DIALOG_CLOSED_BY_SET),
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
                name: "show",
                id: N_DIALOG_SHOW,
                length: 0,
            },
            Method {
                name: "showModal",
                id: N_DIALOG_SHOW_MODAL,
                length: 0,
            },
            Method {
                name: "close",
                id: N_DIALOG_CLOSE,
                length: 0,
            },
            Method {
                name: "requestClose",
                id: N_DIALOG_REQUEST_CLOSE,
                length: 0,
            },
        ],
    )?;
    Ok(())
}

impl<'gc> Interp<'gc> {
    /// The receiver's handle, requiring an HTML `dialog` element (WHATWG HTML
    /// §4.11).
    fn dialog_receiver(&mut self, this: Val<'gc>) -> Result<u64, Fail<'gc>> {
        let handle = self.dom_element_handle(this)?;
        let namespace = self.dom_host_call(|host| host.namespace_uri(handle))?;
        if namespace.as_deref() != Some(HTML_NAMESPACE_URI) {
            return Err(self.type_error("Illegal invocation"));
        }
        let name = self.dom_host_call(|host| host.local_name(handle))?;
        if name != "dialog" {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(handle)
    }

    /// Optional `DOMString` method argument: omitted or `undefined` yields
    /// `None`; any other value goes through `ToString` (WHATWG Web IDL
    /// §3.2.15, optional argument without a default).
    fn dialog_optional_string(
        &mut self,
        args: &[Val<'gc>],
        index: usize,
    ) -> Result<Option<String>, Fail<'gc>> {
        let Some(&value) = args.get(index) else {
            return Ok(None);
        };
        if self.is_undefined(value) {
            return Ok(None);
        }
        Ok(Some(self.to_string(value)?))
    }

    fn dialog_return_value(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let dialog = self.dialog_receiver(this)?;
        let value = self.dom_host_call(|host| host.dialog_return_value(dialog))?;
        self.new_string(&value)
    }

    fn set_dialog_return_value(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let dialog = self.dialog_receiver(this)?;
        let text = self.to_string(value)?;
        self.dom_host_call(|host| host.set_dialog_return_value(dialog, &text))?;
        Ok(Val::undef())
    }

    fn dialog_closed_by(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let dialog = self.dialog_receiver(this)?;
        let value = self.dom_host_call(|host| host.dialog_closed_by(dialog))?;
        self.new_string(&value)
    }

    fn set_dialog_closed_by(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let dialog = self.dialog_receiver(this)?;
        let text = self.to_string(value)?;
        self.dom_host_call(|host| host.set_dialog_closed_by(dialog, &text))?;
        Ok(Val::undef())
    }

    fn dialog_show(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let dialog = self.dialog_receiver(this)?;
        self.dom_host_call(|host| host.dialog_show(dialog))?;
        Ok(Val::undef())
    }

    fn dialog_show_modal(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let dialog = self.dialog_receiver(this)?;
        self.dom_host_call(|host| host.dialog_show_modal(dialog))?;
        Ok(Val::undef())
    }

    fn dialog_close(&mut self, this: Val<'gc>, args: &[Val<'gc>]) -> Result<Val<'gc>, Fail<'gc>> {
        let dialog = self.dialog_receiver(this)?;
        let return_value = self.dialog_optional_string(args, 0)?;
        self.dom_host_call(|host| host.dialog_close(dialog, return_value.as_deref()))?;
        Ok(Val::undef())
    }

    fn dialog_request_close(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let dialog = self.dialog_receiver(this)?;
        let return_value = self.dialog_optional_string(args, 0)?;
        self.dom_host_call(|host| host.dialog_request_close(dialog, return_value.as_deref()))?;
        Ok(Val::undef())
    }
}
