//! HTML forms: `Document.forms`, `HTMLFormElement`, form controls, and `FormData`.
//!
//! Spec: WHATWG HTML §4.10 (forms), §4.10.18.3 (form ownership), §4.10.18.5
//! (`name`, `value`, `checked`, `disabled`), §4.10.21 (constraint validation),
//! §4.10.23 (reset), and WHATWG XHR §5.1 (`FormData`). The host owns the tree
//! and every piece of control state: this module only brands receivers, converts
//! arguments, and calls the `DomHost` form services. The VM keeps no form
//! state of its own.
//!
//! Every interface here chains through `HTMLElement.prototype` and the element
//! wrapper picks it by local name in `dom_element_proto_root`. The
//! collections `document.forms`, `form.elements`, and `select.options` are host
//! snapshots, matching the rest of this tier; `selectedIndex`, `option.selected`,
//! and the form control state are read live from the host on every access.
//!
//! `HTMLFormElement`'s named getter (`form[name]`) is live: the interpreter's
//! property-miss path consults `form_named_get` for a form wrapper, so a control
//! appended after the wrapper existed is still reachable by name.
//! `HTMLFormControlsCollection` named access (`elements[name]`) is installed as
//! own properties on the snapshot collection, because a collection has no
//! named-property exotic hook; `elements.namedItem` answers from the same
//! snapshot and never shadows `length`, `item`, or `namedItem`.
//!
//! `FormData` values are strings: this tier has no `File`/`Blob` constructor, so
//! a file input contributes its (empty) entry-list value and `append`/`set`
//! convert through `ToString`. That is the string subset of WHATWG XHR §5.1.

use ae_gc::Gc;

use super::exec_run::fail_gc;
use super::{CallMode, Fail, Interp, PKey, Val, host};
use crate::cell::{JsCell, KIND_DOM_COLLECTION};
use crate::native::{
    DOM_FORM_DATA_PROTO_ROOT, DOM_HTML_COLLECTION_PROTO_ROOT, DOM_HTML_FORM_CONTROLS_PROTO_ROOT,
    DOM_HTML_FORM_PROTO_ROOT, apply_new_target,
};

/// The HTML namespace, WHATWG Infra §6.
const HTML_NAMESPACE_URI: &str = "http://www.w3.org/1999/xhtml";

/// `HTMLCollection` brand for collections over arbitrary elements.
const COLLECTION_HTML: u32 = 1;
/// `HTMLFormControlsCollection` brand for `form.elements`.
const COLLECTION_FORM_CONTROLS: u32 = 2;
/// `FormData` brand; it shares the collection cell shape for its entries array.
const FORM_DATA_KIND: u32 = 3;

/// A value no option can carry. Setting a `select`'s IDL value to it leaves
/// every option unselected, which is how `selectedIndex = -1` clears the
/// selection through the host's value-based select state.
const NO_OPTION_VALUE: &str = "\u{0}aux.no-option";

/// Member names a named property must not shadow on `HTMLFormControlsCollection`
/// (WHATWG HTML §4.10.4 and Web IDL §3.7.6).
const COLLECTION_RESERVED: [&str; 4] = ["length", "item", "namedItem", "constructor"];

/// The HTML element interfaces this module brands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FormInterface {
    Form,
    Input,
    TextArea,
    Select,
    Option,
    Button,
    FieldSet,
}

/// The `HTMLElement` interfaces that carry the shared `name` member.
const NAME_INTERFACES: [FormInterface; 6] = [
    FormInterface::Form,
    FormInterface::Input,
    FormInterface::TextArea,
    FormInterface::Select,
    FormInterface::Button,
    FormInterface::FieldSet,
];

/// The interfaces that carry `disabled` and `form`.
const DISABLEABLE: [FormInterface; 5] = [
    FormInterface::Input,
    FormInterface::TextArea,
    FormInterface::Select,
    FormInterface::Button,
    FormInterface::FieldSet,
];

/// The interfaces that carry the IDL `value` (WHATWG HTML §4.10.18.5).
const VALUE_INTERFACES: [FormInterface; 4] = [
    FormInterface::Input,
    FormInterface::TextArea,
    FormInterface::Select,
    FormInterface::Button,
];

impl<'gc> Interp<'gc> {
    /// Whether `value` is a branded `FormData` platform object (WHATWG XHR §5.1).
    pub(crate) fn form_data_is_branded(&mut self, value: Val<'gc>) -> Result<bool, Fail<'gc>> {
        let Some(cell) = value.cell else {
            return Ok(false);
        };
        if self.kind(cell)? != KIND_DOM_COLLECTION {
            return Ok(false);
        }
        Ok(self.scope.get(cell).map_err(fail_gc)?.primitive_id() == FORM_DATA_KIND)
    }

    /// The HTML element interface a live handle belongs to, if any.
    fn form_interface(&mut self, handle: u64) -> Result<Option<FormInterface>, Fail<'gc>> {
        if self.dom_host_call(|host| host.node_type(handle))? != 1 {
            return Ok(None);
        }
        if self
            .dom_host_call(|host| host.namespace_uri(handle))?
            .as_deref()
            != Some(HTML_NAMESPACE_URI)
        {
            return Ok(None);
        }
        let local_name = self.dom_host_call(|host| host.local_name(handle))?;
        Ok(match local_name.as_str() {
            "form" => Some(FormInterface::Form),
            "input" => Some(FormInterface::Input),
            "textarea" => Some(FormInterface::TextArea),
            "select" => Some(FormInterface::Select),
            "option" => Some(FormInterface::Option),
            "button" => Some(FormInterface::Button),
            "fieldset" => Some(FormInterface::FieldSet),
            _ => None,
        })
    }

    /// The receiver's handle with the Web IDL interface brand check.
    fn form_receiver(
        &mut self,
        this: Val<'gc>,
        allowed: &[FormInterface],
    ) -> Result<u64, Fail<'gc>> {
        let handle = match this.cell {
            Some(_) => self.dom_handle(this)?,
            None => return Err(self.type_error("Illegal invocation")),
        };
        match self.form_interface(handle)? {
            Some(interface) if allowed.contains(&interface) => Ok(handle),
            _ => Err(self.type_error("Illegal invocation")),
        }
    }

    /// A reflected `DOMString` member over the `name` content attribute.
    /// Reads a reflected `DOMString` member: the null-namespace content
    /// attribute, or the empty string when absent (WHATWG HTML §2.4,
    /// reflection reads the content attribute, and a namespaced attribute is
    /// never the content attribute).
    fn form_reflected(&mut self, handle: u64, name: &str) -> Result<String, Fail<'gc>> {
        Ok(self
            .dom_host_call(|host| host.get_attribute_ns(handle, None, name))?
            .unwrap_or_default())
    }

    /// Sets a reflected `DOMString` member on the null-namespace content
    /// attribute, leaving any same-named namespaced attribute untouched.
    fn set_form_reflected(
        &mut self,
        handle: u64,
        name: &str,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let text = self.to_string(value)?;
        self.dom_host_call(|host| host.set_attribute_ns(handle, None, name, &text))?;
        Ok(Val::undef())
    }

    /// `Document.forms`, WHATWG HTML §4.10.4.
    pub(crate) fn dom_document_forms(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let document = self.dom_document_handle(this)?;
        self.dom_versioned_collection(document, "forms", |vm| {
            let forms = vm.dom_host_call(|host| host.forms())?;
            vm.dom_collection(&forms, DOM_HTML_COLLECTION_PROTO_ROOT, COLLECTION_HTML)
        })
    }

    /// `HTMLFormElement.elements`, WHATWG HTML §4.10.4: the listed elements whose
    /// form owner is the form, in tree order.
    pub(crate) fn dom_form_elements(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let form = self.form_receiver(this, &[FormInterface::Form])?;
        self.dom_versioned_collection(form, "elements", |vm| {
            let controls = vm.dom_host_call(|host| host.form_controls(form))?;
            let collection = vm.dom_collection(
                &controls,
                DOM_HTML_FORM_CONTROLS_PROTO_ROOT,
                COLLECTION_FORM_CONTROLS,
            )?;
            if let Some(cell) = collection.cell {
                vm.form_define_named(cell, &controls)?;
            }
            Ok(collection)
        })
    }

    /// `HTMLFormElement.length`: the number of listed elements.
    pub(crate) fn dom_form_length(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let form = self.form_receiver(this, &[FormInterface::Form])?;
        let controls = self.dom_host_call(|host| host.form_controls(form))?;
        Ok(Val::number(f64::from(
            u32::try_from(controls.len()).unwrap_or(u32::MAX),
        )))
    }

    /// `HTMLFormControlsCollection.namedItem(name)`.
    ///
    /// Spec: WHATWG HTML §4.10.4. When exactly one non-radio control matches,
    /// it answers that element; a radio button group, or several matches,
    /// answers a `RadioNodeList` in tree order.
    pub(crate) fn dom_form_controls_named_item(
        &mut self,
        this: Val<'gc>,
        name: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let items = self.dom_collection_items(this)?;
        let name = self.to_string(name)?;
        if name.is_empty() {
            return Ok(Val::null());
        }
        let length = self.form_collection_len(items)?;
        let mut matches = Vec::new();
        let mut single_is_radio = false;
        for index in 0..length {
            let wrapper = self.get(items, PKey::Index(index), items)?;
            let handle = self.dom_handle(wrapper)?;
            if self.form_reflected(handle, "id")? == name
                || self.form_reflected(handle, "name")? == name
            {
                let local = self.dom_host_call(|host| host.local_name(handle))?;
                let type_name = self
                    .dom_host_call(|host| host.get_attribute(handle, "type"))?
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                single_is_radio = local == "input" && type_name == "radio";
                matches.push((handle, wrapper));
                if matches.len() > 1 {
                    break;
                }
            }
        }
        match matches.len() {
            0 => Ok(Val::null()),
            1 if !single_is_radio => Ok(matches[0].1),
            _ => {
                let handles: Vec<u64> = matches.iter().map(|(handle, _)| *handle).collect();
                self.collections_radio_node_list(&handles)
            }
        }
    }

    /// `HTMLFormElement.submit()`, WHATWG HTML §4.10.21.3.1.
    ///
    /// `submit()` fires no `submit` event and runs no validation; the engine has
    /// no navigation, so the submission itself is the host entry list.
    pub(crate) fn dom_form_submit(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let form = self.form_receiver(this, &[FormInterface::Form])?;
        self.dom_host_call(|host| host.submit_form(form, None))?;
        Ok(Val::undef())
    }

    /// `HTMLFormElement.requestSubmit(submitter)`, WHATWG HTML §4.10.21.3.2:
    /// validate the submitter, fire a cancelable `submit` event, then build the
    /// entry list unless a listener canceled it.
    pub(crate) fn dom_form_request_submit(
        &mut self,
        this: Val<'gc>,
        submitter: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let form = self.form_receiver(this, &[FormInterface::Form])?;
        let submitter = if self.is_undefined(submitter) || self.is_null(submitter) {
            None
        } else {
            let submitter = self.dom_element_handle(submitter)?;
            self.form_validate_submitter(form, submitter)?;
            Some(submitter)
        };
        if !self.form_dispatch(form, "submit")? {
            self.dom_host_call(|host| host.submit_form(form, submitter))?;
            self.dom_host_call(|host| {
                host.accept_submission(form);
                Ok::<(), crate::DomHostError>(())
            })?;
        }
        Ok(Val::undef())
    }

    /// Validates `requestSubmit`'s submitter argument: it must be a submit
    /// button owned by `form`.
    ///
    /// Spec: WHATWG HTML §4.10.21.3.2 steps 1–2: a non-submit-button throws
    /// `TypeError` and a button owned by another form throws `NotFoundError`.
    fn form_validate_submitter(&mut self, form: u64, submitter: u64) -> Result<(), Fail<'gc>> {
        let submit_button = match self.form_interface(submitter)? {
            Some(FormInterface::Button) => {
                let kind = self.form_reflected(submitter, "type")?;
                (if kind.is_empty() {
                    "submit".to_owned()
                } else {
                    kind.to_ascii_lowercase()
                }) == "submit"
            }
            Some(FormInterface::Input) => matches!(
                self.form_reflected(submitter, "type")?
                    .to_ascii_lowercase()
                    .as_str(),
                "submit" | "image"
            ),
            _ => false,
        };
        if !submit_button {
            return Err(
                self.type_error("The specified element is not a submit button for this form")
            );
        }
        if self.dom_host_call(|host| host.form_owner(submitter))? != Some(form) {
            return Err(self.dom_exception(
                "NotFoundError",
                "The specified element is not owned by this form element",
            ));
        }
        Ok(())
    }

    /// `HTMLFormElement.reset()`, WHATWG HTML §4.10.23: fire a cancelable
    /// `reset` event, then run the host reset algorithm unless canceled.
    pub(crate) fn dom_form_reset(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let form = self.form_receiver(this, &[FormInterface::Form])?;
        if !self.form_dispatch(form, "reset")? {
            self.dom_host_call(|host| host.reset_form(form))?;
        }
        Ok(Val::undef())
    }

    /// `HTMLFormElement.checkValidity()`, WHATWG HTML §4.10.21.3.
    pub(crate) fn dom_form_check_validity(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let form = self.form_receiver(this, &[FormInterface::Form])?;
        let valid = self.dom_host_call(|host| host.check_validity(form))?;
        Ok(Val::bool(valid))
    }

    /// `HTMLFormElement.reportValidity()`, WHATWG HTML §4.10.21.3.
    pub(crate) fn dom_form_report_validity(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let form = self.form_receiver(this, &[FormInterface::Form])?;
        let valid = self.dom_host_call(|host| host.report_validity(form))?;
        Ok(Val::bool(valid))
    }

    /// Dispatches a cancelable, non-composed event on `target`; `true` when a
    /// listener canceled it.
    fn form_dispatch(&mut self, target: u64, event_type: &str) -> Result<bool, Fail<'gc>> {
        let init = self.new_object()?;
        self.set_str(init, "bubbles", Val::bool(true), false)?;
        self.set_str(init, "cancelable", Val::bool(true), false)?;
        let type_arg = self.new_string(event_type)?;
        let event =
            self.dom_event_constructor(type_arg, init, Val::undef(), true, false, false, 1)?;
        // The user agent fires these, even for a script's `requestSubmit()`
        // (WHATWG DOM §2.9).
        self.dom_event_trust(event)?;
        let target = self.dom_wrap(target)?;
        self.dom_dispatch_event(target, event, 1)?;
        let prevented = self.dom_event_default_prevented(event)?;
        self.to_boolean(prevented)
    }

    /// The shared `name` getter for every form interface.
    pub(crate) fn dom_control_name(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.form_receiver(this, &NAME_INTERFACES)?;
        let name = self.form_reflected(handle, "name")?;
        self.new_string(&name)
    }

    /// The shared `name` setter.
    pub(crate) fn dom_set_control_name(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.form_receiver(this, &NAME_INTERFACES)?;
        self.set_form_reflected(handle, "name", value)
    }

    /// `disabled` getter (WHATWG HTML §4.10.18.5).
    pub(crate) fn dom_control_disabled(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.form_receiver(this, &DISABLEABLE)?;
        let disabled = self.dom_host_call(|host| host.control_disabled(handle))?;
        Ok(Val::bool(disabled))
    }

    /// `disabled` setter: reflects the attribute and updates the host's stored
    /// disabled flag so the entry list sees the same state.
    pub(crate) fn dom_set_control_disabled(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.form_receiver(this, &DISABLEABLE)?;
        let disabled = self.to_boolean(value)?;
        self.dom_host_call(|host| host.set_control_disabled(handle, disabled))?;
        Ok(Val::undef())
    }

    /// `form` getter (WHATWG HTML §4.10.18.3).
    pub(crate) fn dom_control_form(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.form_receiver(this, &DISABLEABLE)?;
        match self.dom_host_call(|host| host.form_owner(handle))? {
            Some(form) => self.dom_wrap(form),
            None => Ok(Val::null()),
        }
    }

    /// The IDL `value` getter shared by input, textarea, select, and button.
    pub(crate) fn dom_control_value(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.form_receiver(this, &VALUE_INTERFACES)?;
        let value = self.dom_host_call(|host| host.control_value(handle))?;
        self.new_string(&value)
    }

    /// The IDL `value` setter.
    pub(crate) fn dom_set_control_value(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.form_receiver(this, &VALUE_INTERFACES)?;
        let text = self.to_string(value)?;
        self.forms_set_value_from_script(handle, &text)?;
        Ok(Val::undef())
    }

    /// `HTMLInputElement.checked` (WHATWG HTML §4.10.5.1.1).
    pub(crate) fn dom_input_checked(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.form_receiver(this, &[FormInterface::Input])?;
        let checked = self.dom_host_call(|host| host.control_checked(handle))?;
        Ok(Val::bool(checked))
    }

    /// `HTMLInputElement.checked` setter; a non-checkable input is a no-op.
    pub(crate) fn dom_set_input_checked(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.form_receiver(this, &[FormInterface::Input])?;
        let checked = self.to_boolean(value)?;
        self.dom_host_call(|host| host.set_control_checked(handle, checked))?;
        Ok(Val::undef())
    }

    /// `type` getter for input, button, textarea, and select.
    ///
    /// Spec: WHATWG HTML §4.10.5.1.2, §4.10.6, §4.10.7, §4.10.9. Input and
    /// button reflect the `type` attribute with their defaults; textarea and
    /// select compute their type from the element kind.
    pub(crate) fn dom_control_type(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.form_receiver(
            this,
            &[
                FormInterface::Input,
                FormInterface::Button,
                FormInterface::TextArea,
                FormInterface::Select,
            ],
        )?;
        let interface = self.form_interface(handle)?;
        let kind = match interface {
            Some(FormInterface::TextArea) => "textarea".to_owned(),
            Some(FormInterface::Select) => {
                let multiple = self
                    .dom_host_call(|host| host.get_attribute(handle, "multiple"))?
                    .is_some();
                if multiple {
                    "select-multiple".to_owned()
                } else {
                    "select-one".to_owned()
                }
            }
            Some(FormInterface::Button) => {
                let kind = self.form_reflected(handle, "type")?;
                if kind.is_empty() {
                    "submit".to_owned()
                } else {
                    kind.to_ascii_lowercase()
                }
            }
            _ => {
                let kind = self.form_reflected(handle, "type")?;
                if kind.is_empty() {
                    "text".to_owned()
                } else {
                    kind.to_ascii_lowercase()
                }
            }
        };
        self.new_string(&kind)
    }

    /// `type` setter for input and button; the other interfaces have no setter.
    pub(crate) fn dom_set_control_type(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.form_receiver(this, &[FormInterface::Input, FormInterface::Button])?;
        self.set_form_reflected(handle, "type", value)
    }

    /// The `option` elements of `select` in tree order, skipping a nested
    /// `select`'s subtree (WHATWG HTML §4.10.7, "list of options").
    pub(crate) fn select_options(&mut self, select: u64) -> Result<Vec<u64>, Fail<'gc>> {
        let mut options = Vec::new();
        self.collect_options(select, &mut options)?;
        Ok(options)
    }

    fn collect_options(&mut self, parent: u64, options: &mut Vec<u64>) -> Result<(), Fail<'gc>> {
        let children = self.dom_host_call(|host| host.child_nodes(parent))?;
        for child in children {
            if self.dom_host_call(|host| host.node_type(child))? != 1 {
                continue;
            }
            match self.form_interface(child)? {
                Some(FormInterface::Option) => options.push(child),
                Some(FormInterface::Select) => {}
                _ => self.collect_options(child, options)?,
            }
        }
        Ok(())
    }

    /// The nearest `select` ancestor of `option`, if any.
    fn option_owner_select(&mut self, option: u64) -> Result<Option<u64>, Fail<'gc>> {
        let mut cursor = self.dom_host_call(|host| host.parent(option))?;
        while let Some(node) = cursor {
            if self.form_interface(node)? == Some(FormInterface::Select) {
                return Ok(Some(node));
            }
            cursor = self.dom_host_call(|host| host.parent(node))?;
        }
        Ok(None)
    }

    /// `option.index`: the option's position in its select, or -1.
    fn option_index_of(&mut self, option: u64) -> Result<i32, Fail<'gc>> {
        let Some(select) = self.option_owner_select(option)? else {
            return Ok(-1);
        };
        let options = self.select_options(select)?;
        Ok(options
            .iter()
            .position(|candidate| *candidate == option)
            .and_then(|index| i32::try_from(index).ok())
            .unwrap_or(-1))
    }

    /// `option.value` per WHATWG HTML §4.10.10: the `value` attribute, else the
    /// option's text.
    fn option_value_of(&mut self, option: u64) -> Result<String, Fail<'gc>> {
        match self.dom_host_call(|host| host.get_attribute(option, "value"))? {
            Some(value) => Ok(value),
            None => self.option_text_of(option),
        }
    }

    /// `option.text`: descendant text with ASCII whitespace stripped and
    /// collapsed (WHATWG HTML §4.10.10).
    fn option_text_of(&mut self, option: u64) -> Result<String, Fail<'gc>> {
        let text = self.dom_host_call(|host| host.text_content(option))?;
        Ok(text.split_ascii_whitespace().collect::<Vec<_>>().join(" "))
    }

    /// `HTMLSelectElement.selectedIndex` (WHATWG HTML §4.10.7).
    ///
    /// The host stores selectedness as the chosen option set, so this engine
    /// derives the index from the select's IDL value. A document with two
    /// options of equal value reports the first, which is also the option the
    /// value setter would choose.
    pub(crate) fn dom_select_selected_index(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let select = self.form_receiver(this, &[FormInterface::Select])?;
        let options = self.select_options(select)?;
        if options.is_empty() {
            return Ok(Val::number(-1.0));
        }
        let value = self.dom_host_call(|host| host.control_value(select))?;
        let mut selected = -1i32;
        for (index, option) in options.iter().enumerate() {
            if self.option_value_of(*option)? == value {
                selected = i32::try_from(index).unwrap_or(i32::MAX);
                break;
            }
        }
        Ok(Val::number(f64::from(selected)))
    }

    /// `HTMLSelectElement.selectedIndex` setter. A negative or out-of-range
    /// index leaves every option unselected, as the spec requires.
    pub(crate) fn dom_set_select_selected_index(
        &mut self,
        this: Val<'gc>,
        index: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let select = self.form_receiver(this, &[FormInterface::Select])?;
        let index = self.to_integer(index)?;
        let options = self.select_options(select)?;
        let chosen = if index >= 0.0 {
            usize::try_from(index as u64)
                .ok()
                .and_then(|index| options.get(index).copied())
        } else {
            None
        };
        let value = match chosen {
            Some(option) => self.option_value_of(option)?,
            None => NO_OPTION_VALUE.to_owned(),
        };
        self.dom_host_call(|host| host.set_control_value(select, &value))?;
        Ok(Val::undef())
    }

    /// `HTMLSelectElement.options`; an `HTMLOptionsCollection` in tree order.
    pub(crate) fn dom_select_options(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let select = self.form_receiver(this, &[FormInterface::Select])?;
        self.dom_versioned_collection(select, "options", |vm| {
            let options = vm.select_options(select)?;
            vm.collections_options_collection(this, &options)
        })
    }

    /// `HTMLSelectElement.length`: the number of options.
    pub(crate) fn dom_select_length(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let select = self.form_receiver(this, &[FormInterface::Select])?;
        let options = self.select_options(select)?;
        Ok(Val::number(f64::from(
            u32::try_from(options.len()).unwrap_or(u32::MAX),
        )))
    }

    /// `HTMLSelectElement.prototype.add(element, before = null)` (WHATWG HTML §4.10.7).
    pub(crate) fn dom_select_add(
        &mut self,
        this: Val<'gc>,
        element: Val<'gc>,
        before: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let select = self.form_receiver(this, &[FormInterface::Select])?;
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        let elem_handle = self.dom_node_argument(element)?;
        let tag = self.dom_host_call(|host| host.tag_name(elem_handle))?;
        let is_option_or_optgroup = self.dom_host_call(|host| host.node_type(elem_handle))? == 1
            && (tag.eq_ignore_ascii_case("option") || tag.eq_ignore_ascii_case("optgroup"));
        if !is_option_or_optgroup {
            return Err(self.type_error(
                "parameter 1 is not of type 'HTMLOptionElement' or 'HTMLOptGroupElement'",
            ));
        }
        let before_node = if let Some(cell) = before.cell
            && self.kind(cell)? == crate::cell::KIND_DOM_NODE
        {
            Some(self.dom_cell_handle(cell)?)
        } else {
            None
        };
        let (parent, reference) = if arg_count < 2 || self.is_nullish(before) {
            (select, None)
        } else if let Some(before_handle) = before_node {
            if before_handle == elem_handle {
                return Ok(Val::undef());
            }
            if !self.dom_host_call(|host| host.contains(select, before_handle))?
                || before_handle == select
            {
                return Err(self.dom_exception(
                    "NotFoundError",
                    "The node before which the new node is to be inserted is not a child of this select.",
                ));
            }
            let target_parent = self
                .dom_host_call(|host| host.parent(before_handle))?
                .unwrap_or(select);
            (target_parent, Some(before_handle))
        } else {
            let index = self.to_integer(before)?;
            let options = self.select_options(select)?;
            let target = if index >= 0.0 {
                usize::try_from(index as u64)
                    .ok()
                    .and_then(|idx| options.get(idx).copied())
            } else {
                None
            };
            match target {
                Some(ref_opt) if ref_opt == elem_handle => return Ok(Val::undef()),
                Some(ref_opt) => {
                    let target_parent = self
                        .dom_host_call(|host| host.parent(ref_opt))?
                        .unwrap_or(select);
                    (target_parent, Some(ref_opt))
                }
                None => (select, None),
            }
        };
        if self
            .dom_host_call(|host| host.parent(elem_handle))?
            .is_some()
        {
            self.dom_pre_remove_node(elem_handle)?;
        }
        self.dom_host_call(|host| host.insert_before(parent, elem_handle, reference))?;
        Ok(Val::undef())
    }

    /// `HTMLSelectElement.prototype.remove()` / `remove(index)` (WHATWG HTML §4.10.7).
    ///
    /// With 0 arguments, behaves as `ChildNode.prototype.remove()` (removes the
    /// `<select>` element itself). With an index argument, removes the option at
    /// that index when in bounds.
    pub(crate) fn dom_select_remove(
        &mut self,
        this: Val<'gc>,
        index: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let select = self.form_receiver(this, &[FormInterface::Select])?;
        if arg_count == 0 {
            return self.dom_remove(this);
        }
        let idx = self.to_integer(index)?;
        if idx >= 0.0
            && let Ok(u) = usize::try_from(idx as u64)
        {
            let options = self.select_options(select)?;
            if let Some(&option) = options.get(u)
                && let Some(parent) = self.dom_host_call(|host| host.parent(option))?
            {
                self.dom_pre_remove_node(option)?;
                self.dom_host_call(|host| host.remove_child(parent, option))?;
            }
        }
        Ok(Val::undef())
    }

    /// `HTMLSelectElement.prototype.item(index)` (WHATWG HTML §4.10.7).
    pub(crate) fn dom_select_item(
        &mut self,
        this: Val<'gc>,
        index: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let select = self.form_receiver(this, &[FormInterface::Select])?;
        let idx = self.to_integer(index)?;
        if idx < 0.0 {
            return Ok(Val::null());
        }
        let options = self.select_options(select)?;
        match usize::try_from(idx as u64)
            .ok()
            .and_then(|u| options.get(u).copied())
        {
            Some(option) => self.dom_wrap(option),
            None => Ok(Val::null()),
        }
    }

    /// `HTMLSelectElement.prototype.namedItem(name)` (WHATWG HTML §4.10.7).
    pub(crate) fn dom_select_named_item(
        &mut self,
        this: Val<'gc>,
        name: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let select = self.form_receiver(this, &[FormInterface::Select])?;
        let target = self.to_string(name)?;
        if target.is_empty() {
            return Ok(Val::null());
        }
        let options = self.select_options(select)?;
        for option in options {
            let id = self.dom_host_call(|host| host.get_attribute(option, "id"))?;
            if id.as_deref() == Some(target.as_str()) {
                return self.dom_wrap(option);
            }
            let attr_name = self.dom_host_call(|host| host.get_attribute(option, "name"))?;
            if attr_name.as_deref() == Some(target.as_str()) {
                return self.dom_wrap(option);
            }
        }
        Ok(Val::null())
    }

    /// `HTMLOptionElement.value` getter.
    pub(crate) fn dom_option_value(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let option = self.form_receiver(this, &[FormInterface::Option])?;
        let value = self.option_value_of(option)?;
        self.new_string(&value)
    }

    /// `HTMLOptionElement.value` setter: reflects the `value` attribute.
    pub(crate) fn dom_set_option_value(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let option = self.form_receiver(this, &[FormInterface::Option])?;
        self.set_form_reflected(option, "value", value)
    }

    /// `HTMLOptionElement.text` getter.
    pub(crate) fn dom_option_text(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let option = self.form_receiver(this, &[FormInterface::Option])?;
        let text = self.option_text_of(option)?;
        self.new_string(&text)
    }

    /// `HTMLOptionElement.text` setter: replaces the option's children.
    pub(crate) fn dom_set_option_text(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let option = self.form_receiver(this, &[FormInterface::Option])?;
        let text = self.to_string(value)?;
        self.dom_host_call(|host| host.set_text_content(option, &text))?;
        Ok(Val::undef())
    }

    /// `HTMLOptionElement.selected` getter.
    pub(crate) fn dom_option_selected(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let option = self.form_receiver(this, &[FormInterface::Option])?;
        let Some(select) = self.option_owner_select(option)? else {
            return Ok(Val::bool(false));
        };
        let index = self.option_index_of(option)?;
        if index < 0 {
            return Ok(Val::bool(false));
        }
        let selected = self.selected_index_of(select)?;
        Ok(Val::bool(selected == index))
    }

    /// `HTMLOptionElement.selected` setter.
    pub(crate) fn dom_set_option_selected(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let option = self.form_receiver(this, &[FormInterface::Option])?;
        let selected = self.to_boolean(value)?;
        let Some(select) = self.option_owner_select(option)? else {
            return Ok(Val::undef());
        };
        let index = self.option_index_of(option)?;
        if index < 0 {
            return Ok(Val::undef());
        }
        if selected {
            let option_value = self.option_value_of(option)?;
            self.dom_host_call(|host| host.set_control_value(select, &option_value))?;
        } else if self.selected_index_of(select)? == index {
            self.dom_host_call(|host| host.set_control_value(select, NO_OPTION_VALUE))?;
        }
        Ok(Val::undef())
    }

    /// `HTMLOptionElement.index`.
    pub(crate) fn dom_option_index(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let option = self.form_receiver(this, &[FormInterface::Option])?;
        let index = self.option_index_of(option)?;
        Ok(Val::number(f64::from(index)))
    }

    /// The selected index of `select` without a receiver brand check.
    fn selected_index_of(&mut self, select: u64) -> Result<i32, Fail<'gc>> {
        let options = self.select_options(select)?;
        if options.is_empty() {
            return Ok(-1);
        }
        let value = self.dom_host_call(|host| host.control_value(select))?;
        for (index, option) in options.iter().enumerate() {
            if self.option_value_of(*option)? == value {
                return Ok(i32::try_from(index).unwrap_or(i32::MAX));
            }
        }
        Ok(-1)
    }

    /// `HTMLFormElement`'s named getter, WHATWG HTML §4.10.4: the first form
    /// control whose `name` or `id` is `name`.
    ///
    /// Called from the interpreter's property miss path, so the lookup is live.
    pub(crate) fn form_named_get(
        &mut self,
        cell: Gc<'gc, JsCell>,
        name: &str,
    ) -> Result<Option<Val<'gc>>, Fail<'gc>> {
        if name.is_empty() {
            return Ok(None);
        }
        // The miss path only consults a wrapper whose prototype is exactly
        // `HTMLFormElement.prototype`; every other DOM wrapper stops here
        // without a host call.
        let proto = self
            .scope
            .read_field(cell, |wrapper| wrapper.proto())
            .map_err(fail_gc)?;
        let form_proto = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_HTML_FORM_PROTO_ROOT)
            .map_err(fail_gc)?;
        if proto != Some(form_proto) {
            return Ok(None);
        }
        let form = self.dom_cell_handle(cell)?;
        let controls = self.dom_host_call(|host| host.form_controls(form))?;
        for handle in controls {
            if self.form_reflected(handle, "id")? == name
                || self.form_reflected(handle, "name")? == name
            {
                return Ok(Some(self.dom_wrap(handle)?));
            }
        }
        Ok(None)
    }

    /// Defines one own named property per control name/id on `cell`.
    ///
    /// `HTMLFormControlsCollection`'s named properties do not override its
    /// `length`, `item`, and `namedItem` members (Web IDL §3.7.6), so those
    /// names and array indices are skipped.
    fn form_define_named(
        &mut self,
        cell: Gc<'gc, JsCell>,
        controls: &[u64],
    ) -> Result<(), Fail<'gc>> {
        for handle in controls {
            let wrapper = self.dom_wrap(*handle)?;
            let Some(wrapper_cell) = wrapper.cell else {
                continue;
            };
            let mut names = Vec::new();
            if let Some(name) = self.dom_host_call(|host| host.get_attribute(*handle, "name"))? {
                names.push(name);
            }
            if let Some(id) = self.dom_host_call(|host| host.get_attribute(*handle, "id"))? {
                names.push(id);
            }
            for name in names {
                if name.is_empty() {
                    continue;
                }
                if COLLECTION_RESERVED.contains(&name.as_str())
                    || name.chars().all(|unit| unit.is_ascii_digit())
                {
                    continue;
                }
                let key = PKey::Str(name.into());
                if self.prop_at(cell, &key)?.is_some() {
                    continue;
                }
                self.def_val(cell, &key, Val::from_cell(wrapper_cell), true, true, true)?;
            }
        }
        Ok(())
    }

    /// The entry count of a collection's hidden items array.
    fn form_collection_len(&mut self, items: Val<'gc>) -> Result<u32, Fail<'gc>> {
        let length = self.get_str(items, "length")?;
        let length = self.as_number(length).unwrap_or(0.0);
        Ok(u32::try_from(length.max(0.0) as u64).unwrap_or(u32::MAX))
    }

    /// The FormData entries array behind `this`, with the Web IDL brand check.
    fn form_data_entries(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.kind(cell)? != KIND_DOM_COLLECTION
            || self.scope.get(cell).map_err(fail_gc)?.primitive_id() != FORM_DATA_KIND
        {
            return Err(self.type_error("Illegal invocation"));
        }
        match self
            .scope
            .read_field(cell, |collection| collection.target())
            .map_err(fail_gc)?
        {
            Some(entries) => Ok(Val::from_cell(entries)),
            None => Err(host("FormData lost its entries")),
        }
    }

    /// The `(name, value)` pair at `index` of the entries array.
    fn form_data_entry(
        &mut self,
        entries: Val<'gc>,
        index: u32,
    ) -> Result<(String, Val<'gc>), Fail<'gc>> {
        let pair = self.get(entries, PKey::Index(index), entries)?;
        let name = self.get(pair, PKey::Index(0), pair)?;
        let value = self.get(pair, PKey::Index(1), pair)?;
        Ok((self.to_string(name)?, value))
    }

    /// Pushes one `(name, value)` pair onto the entries array (`value` is a JS
    /// string or a `File` object).
    fn form_data_push_val(
        &mut self,
        entries: Val<'gc>,
        name: &str,
        value: Val<'gc>,
    ) -> Result<(), Fail<'gc>> {
        let index = self.form_collection_len(entries)?;
        let pair = self.new_array()?;
        let name_value = self.new_string(name)?;
        self.set_str(pair, "0", name_value, false)?;
        self.set_str(pair, "1", value, false)?;
        self.set_str(entries, &index.to_string(), pair, false)
    }

    /// Pushes one string pair onto the entries array.
    fn form_data_push(
        &mut self,
        entries: Val<'gc>,
        name: &str,
        value: &str,
    ) -> Result<(), Fail<'gc>> {
        let value_val = self.new_string(value)?;
        self.form_data_push_val(entries, name, value_val)
    }

    /// Replaces the whole entries array with `entries`.
    fn form_data_replace(
        &mut self,
        array: Val<'gc>,
        entries: &[(String, Val<'gc>)],
    ) -> Result<(), Fail<'gc>> {
        self.set_str(array, "length", Val::number(0.0), false)?;
        for (name, value) in entries {
            self.form_data_push_val(array, name, *value)?;
        }
        Ok(())
    }

    /// Every `(name, value)` pair of a FormData receiver.
    fn form_data_snapshot(
        &mut self,
        this: Val<'gc>,
    ) -> Result<(Val<'gc>, Vec<(String, Val<'gc>)>), Fail<'gc>> {
        let entries = self.form_data_entries(this)?;
        let length = self.form_collection_len(entries)?;
        let mut pairs = Vec::with_capacity(usize::try_from(length).unwrap_or(0));
        for index in 0..length {
            pairs.push(self.form_data_entry(entries, index)?);
        }
        Ok((entries, pairs))
    }

    /// Whether `v` is a branded `FormData` object.
    pub(crate) fn is_form_data_value(&mut self, v: Val<'gc>) -> Result<bool, Fail<'gc>> {
        let Some(cell) = v.cell else {
            return Ok(false);
        };
        Ok(self.kind(cell)? == KIND_DOM_COLLECTION
            && self.scope.get(cell).map_err(fail_gc)?.primitive_id() == FORM_DATA_KIND)
    }

    /// WHATWG XHR §5.1 "create an entry" conversion for `FormData.append` / `set`.
    fn form_data_normalize_value(
        &mut self,
        value: Val<'gc>,
        filename: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if self.is_blob_value(value)? {
            let has_filename = arg_count >= 3 && !self.is_undefined(filename);
            if has_filename {
                let fname = self.to_string(filename)?;
                let (bytes, mime) = self.blob_bytes_and_type(value)?;
                let now_ms = (1_700_000_000_000.0 + self.performance.now_ms()).floor();
                return self.alloc_file_object(bytes, &fname, &mime, now_ms);
            }
            if self.is_file_value(value)? {
                return Ok(value);
            }
            let (bytes, mime) = self.blob_bytes_and_type(value)?;
            let now_ms = (1_700_000_000_000.0 + self.performance.now_ms()).floor();
            return self.alloc_file_object(bytes, "blob", &mime, now_ms);
        }
        if arg_count >= 3 {
            return Err(self.type_error(
                "FormData 3-argument overload requires parameter 2 to be of type 'Blob'",
            ));
        }
        let s = self.to_string(value)?;
        self.new_string(&s)
    }

    /// `new FormData(form?)`, WHATWG XHR §5.1.
    pub(crate) fn dom_form_data_constructor(
        &mut self,
        form: Val<'gc>,
        new_target: Val<'gc>,
        construct: bool,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !construct {
            return Err(self.type_error("Constructor FormData requires 'new'"));
        }
        let proto = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_FORM_DATA_PROTO_ROOT)
            .map_err(fail_gc)?;
        let entries = self.new_array()?;
        let Some(entries_cell) = entries.cell else {
            return Err(host("FormData entries are not an object"));
        };
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_DOM_COLLECTION);
            cell.set_proto(token.field(proto));
            cell.set_target(token.field(entries_cell));
            cell.set_primitive_id(FORM_DATA_KIND);
            cell
        })?;
        let this = Val::from_cell(cell);
        if arg_count > 0 && !self.is_undefined(form) {
            let form = self.form_receiver(form, &[FormInterface::Form])?;
            let collected = self.dom_host_call(|host| host.submit_form(form, None))?;
            for (name, value) in collected {
                self.form_data_push(entries, &name, &value)?;
            }
        }
        apply_new_target(self, this, new_target)
    }

    /// `FormData.append(name, value, filename?)`.
    pub(crate) fn dom_form_data_append(
        &mut self,
        this: Val<'gc>,
        name: Val<'gc>,
        value: Val<'gc>,
        filename: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let entries = self.form_data_entries(this)?;
        if arg_count < 2 {
            return Err(self.type_error(&format!(
                "2 arguments required, but only {arg_count} present"
            )));
        }
        let name = self.to_string(name)?;
        let entry_val = self.form_data_normalize_value(value, filename, arg_count)?;
        self.form_data_push_val(entries, &name, entry_val)?;
        Ok(Val::undef())
    }

    /// `FormData.delete(name)`.
    pub(crate) fn dom_form_data_delete(
        &mut self,
        this: Val<'gc>,
        name: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let name = self.to_string(name)?;
        let (entries, pairs) = self.form_data_snapshot(this)?;
        let kept: Vec<(String, Val<'gc>)> = pairs
            .into_iter()
            .filter(|(entry, _)| *entry != name)
            .collect();
        self.form_data_replace(entries, &kept)?;
        Ok(Val::undef())
    }

    /// `FormData.get(name)`: the first matching value or `null`.
    pub(crate) fn dom_form_data_get(
        &mut self,
        this: Val<'gc>,
        name: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let name = self.to_string(name)?;
        let (_, pairs) = self.form_data_snapshot(this)?;
        match pairs.into_iter().find(|(entry, _)| *entry == name) {
            Some((_, value)) => Ok(value),
            None => Ok(Val::null()),
        }
    }

    /// `FormData.getAll(name)`.
    pub(crate) fn dom_form_data_get_all(
        &mut self,
        this: Val<'gc>,
        name: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let name = self.to_string(name)?;
        let (_, pairs) = self.form_data_snapshot(this)?;
        let values = self.new_array()?;
        let mut index = 0u32;
        for (entry, value) in pairs {
            if entry != name {
                continue;
            }
            self.set_str(values, &index.to_string(), value, false)?;
            index = index.saturating_add(1);
        }
        Ok(values)
    }

    /// `FormData.has(name)`.
    pub(crate) fn dom_form_data_has(
        &mut self,
        this: Val<'gc>,
        name: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let name = self.to_string(name)?;
        let (_, pairs) = self.form_data_snapshot(this)?;
        Ok(Val::bool(pairs.iter().any(|(entry, _)| *entry == name)))
    }

    /// `FormData.set(name, value, filename?)`.
    pub(crate) fn dom_form_data_set(
        &mut self,
        this: Val<'gc>,
        name: Val<'gc>,
        value: Val<'gc>,
        filename: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let (entries, pairs) = self.form_data_snapshot(this)?;
        if arg_count < 2 {
            return Err(self.type_error(&format!(
                "2 arguments required, but only {arg_count} present"
            )));
        }
        let name = self.to_string(name)?;
        let entry_val = self.form_data_normalize_value(value, filename, arg_count)?;
        let mut replaced = false;
        let mut updated = Vec::with_capacity(pairs.len() + 1);
        for (entry, existing) in pairs {
            if entry == name {
                if !replaced {
                    updated.push((entry, entry_val));
                    replaced = true;
                }
                continue;
            }
            updated.push((entry, existing));
        }
        if !replaced {
            updated.push((name, entry_val));
        }
        self.form_data_replace(entries, &updated)?;
        Ok(Val::undef())
    }

    /// `FormData.forEach(callback, thisArg)` (Web IDL §3.7.4).
    pub(crate) fn dom_form_data_for_each(
        &mut self,
        this: Val<'gc>,
        callback: Val<'gc>,
        this_arg: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !self.is_callable(callback)? {
            return Err(self.type_error("FormData.forEach callback is not callable"));
        }
        let (_, pairs) = self.form_data_snapshot(this)?;
        self.with_native_roots(|vm| {
            let this_root = vm.root_native(this);
            let callback_root = vm.root_native(callback);
            let this_arg_root = vm.root_native(this_arg);
            let pinned_pairs: Vec<(String, super::NativeRoot<'gc>)> = pairs
                .into_iter()
                .map(|(name, value)| (name, vm.root_native(value)))
                .collect();
            for (name, value_root) in pinned_pairs {
                let name = vm.new_string(&name)?;
                vm.call_value(
                    callback_root.get(vm),
                    this_arg_root.get(vm),
                    &[value_root.get(vm), name, this_root.get(vm)],
                    CallMode::Call,
                )?;
            }
            Ok(Val::undef())
        })
    }

    /// `FormData.prototype.keys` / `values` / `entries` / `@@iterator`.
    pub(crate) fn dom_form_data_iterator(
        &mut self,
        this: Val<'gc>,
        method: &str,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let (_, pairs) = self.form_data_snapshot(this)?;
        let projected = self.new_array()?;
        for (index, (name, value)) in pairs.into_iter().enumerate() {
            let item = match method {
                "keys" => self.new_string(&name)?,
                "values" => value,
                _ => {
                    let pair = self.new_array()?;
                    let name = self.new_string(&name)?;
                    self.set_str(pair, "0", name, false)?;
                    self.set_str(pair, "1", value, false)?;
                    pair
                }
            };
            self.set_str(projected, &index.to_string(), item, false)?;
        }
        let next = self.get_str(projected, "values")?;
        self.call_value(next, projected, &[], CallMode::Call)
    }

    /// Serializes a `FormData` instance into `multipart/form-data` bytes and
    /// its `Content-Type` header string (WHATWG HTML §4.10.22.8).
    pub(crate) fn serialize_form_data_multipart(
        &mut self,
        form_data: Val<'gc>,
    ) -> Result<(Vec<u8>, String), Fail<'gc>> {
        let (_, pairs) = self.form_data_snapshot(form_data)?;
        let boundary = "----AuxEngineFormBoundary7MA4YWxkTrZu0gW";
        let mut out = Vec::new();
        let escape_disp = |s: &str| {
            s.replace('\r', "%0D")
                .replace('\n', "%0A")
                .replace('"', "%22")
        };
        for (name, val) in pairs {
            out.extend_from_slice(b"--");
            out.extend_from_slice(boundary.as_bytes());
            out.extend_from_slice(b"\r\n");
            let esc_name = escape_disp(&name);
            if self.is_file_value(val)? {
                let fname = self.string_property(val, "\0name")?;
                let esc_fname = escape_disp(&fname);
                let (bytes, mime) = self.blob_bytes_and_type(val)?;
                let ct = if mime.is_empty() {
                    "application/octet-stream"
                } else {
                    mime.as_str()
                };
                out.extend_from_slice(
                    format!(
                        "Content-Disposition: form-data; name=\"{esc_name}\"; filename=\"{esc_fname}\"\r\nContent-Type: {ct}\r\n\r\n"
                    )
                    .as_bytes(),
                );
                out.extend_from_slice(&bytes);
                out.extend_from_slice(b"\r\n");
            } else {
                let text = self.to_string(val)?;
                out.extend_from_slice(
                    format!("Content-Disposition: form-data; name=\"{esc_name}\"\r\n\r\n")
                        .as_bytes(),
                );
                out.extend_from_slice(text.as_bytes());
                out.extend_from_slice(b"\r\n");
            }
        }
        out.extend_from_slice(b"--");
        out.extend_from_slice(boundary.as_bytes());
        out.extend_from_slice(b"--\r\n");
        Ok((out, format!("multipart/form-data; boundary={boundary}")))
    }

    /// Parses a `multipart/form-data` or `application/x-www-form-urlencoded`
    /// body into a `FormData` object for `Body.prototype.formData()`.
    pub(crate) fn parse_body_to_form_data(
        &mut self,
        bytes: &[u8],
        content_type: &str,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let fd = self.dom_form_data_constructor(Val::undef(), Val::undef(), true, 0)?;
        let entries = self.form_data_entries(fd)?;
        let lower_ct = content_type.to_ascii_lowercase();
        let essence = lower_ct.split(';').next().unwrap_or_default().trim();
        if essence == "application/x-www-form-urlencoded" {
            let parsed = ae_url::UrlSearchParams::parse_bytes(bytes);
            for (k, v) in parsed.iter() {
                self.form_data_push(entries, k, v)?;
            }
            return Ok(fd);
        }
        if essence == "multipart/form-data" {
            let boundary = content_type
                .split(';')
                .skip(1)
                .find_map(|seg| {
                    let s = seg.trim();
                    let (k, v) = s.split_once('=')?;
                    if k.trim().eq_ignore_ascii_case("boundary") {
                        Some(v.trim().trim_matches('"').to_owned())
                    } else {
                        None
                    }
                })
                .filter(|b| !b.is_empty())
                .ok_or_else(|| self.type_error("Missing multipart/form-data boundary"))?;
            let parsed_parts = parse_multipart_bytes(bytes, &boundary)
                .ok_or_else(|| self.type_error("Malformed multipart/form-data body"))?;
            let now_ms = (1_700_000_000_000.0 + self.performance.now_ms()).floor();
            for (name, filename_opt, part_ct, part_bytes) in parsed_parts {
                if let Some(fname) = filename_opt {
                    let mime = if part_ct.is_empty() {
                        "text/plain"
                    } else {
                        part_ct.as_str()
                    };
                    let file = self.alloc_file_object(part_bytes, &fname, mime, now_ms)?;
                    self.form_data_push_val(entries, &name, file)?;
                } else {
                    let s = String::from_utf8_lossy(&part_bytes);
                    self.form_data_push(entries, &name, &s)?;
                }
            }
            return Ok(fd);
        }
        Err(self.type_error("Body cannot be decoded as FormData"))
    }
}

type MultipartPart = (String, Option<String>, String, Vec<u8>);

fn parse_multipart_bytes(bytes: &[u8], boundary: &str) -> Option<Vec<MultipartPart>> {
    let delim = format!("--{boundary}");
    let d_bytes = delim.as_bytes();
    let mut pos = find_subslice(bytes, d_bytes)?;
    pos += d_bytes.len();
    let mut parts = Vec::new();
    loop {
        if bytes.get(pos..pos + 2) == Some(b"--") {
            return Some(parts);
        }
        if bytes.get(pos..pos + 2) == Some(b"\r\n") {
            pos += 2;
        } else if bytes.get(pos) == Some(&b'\n') {
            pos += 1;
        } else {
            return None;
        }
        let rest = bytes.get(pos..)?;
        let header_end = find_subslice(rest, b"\r\n\r\n")?;
        let header_str = std::str::from_utf8(&rest[..header_end]).ok()?;
        let body_start = pos + header_end + 4;
        let after_headers = bytes.get(body_start..)?;
        let next_delim_rel = find_subslice(after_headers, d_bytes)?;
        if next_delim_rel < 2 || &after_headers[next_delim_rel - 2..next_delim_rel] != b"\r\n" {
            return None;
        }
        let part_body = after_headers[..next_delim_rel - 2].to_vec();
        let mut name_opt: Option<String> = None;
        let mut filename_opt: Option<String> = None;
        let mut part_ct = String::new();
        for line in header_str.split("\r\n") {
            let Some((hk, hv)) = line.split_once(':') else {
                continue;
            };
            let hk_low = hk.trim().to_ascii_lowercase();
            let hv_trim = hv.trim();
            if hk_low == "content-disposition" {
                for seg in hv_trim.split(';') {
                    let s = seg.trim();
                    if let Some((pk, pv)) = s.split_once('=') {
                        let pk_low = pk.trim().to_ascii_lowercase();
                        let val_unq = pv.trim().trim_matches('"').to_owned();
                        if pk_low == "name" {
                            name_opt = Some(val_unq);
                        } else if pk_low == "filename" {
                            filename_opt = Some(val_unq);
                        }
                    }
                }
            } else if hk_low == "content-type" {
                hv_trim.clone_into(&mut part_ct);
            }
        }
        parts.push((name_opt?, filename_opt, part_ct, part_body));
        pos = body_start + next_delim_rel + d_bytes.len();
    }
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}
