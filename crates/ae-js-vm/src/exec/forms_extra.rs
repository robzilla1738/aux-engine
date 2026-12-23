//! HTML form-associated element members beyond the basic control state:
//! labels, text selection APIs, `select` sizing/options, picker operations,
//! meter/progress/option/group/label/fieldset/datalist/details/object/style
//! reflected members, the `Audio` named constructor, and element reflections.
//!
//! Spec: WHATWG HTML §4.10 (forms), §4.10.5 (`input`), §4.10.7 (`select`),
//! §4.10.8 (`datalist`), §4.10.9 (`textarea`), §4.10.10 (`option`/`optgroup`),
//! §4.10.14 (`label`), §4.10.15 (`fieldset`), §4.10.16 (`meter`), §4.10.17
//! (`progress`), §4.10.18 (`output`), §4.11 (`details`, `style`), §4.8.7
//! (`object`), §4.8.4 (`Image`), and §4.8.8 (`Audio`).

use std::collections::HashSet;

use ae_gc::{Gc, GcError, GcScope};

use super::{Fail, Interp, Val, host};
use crate::cell::JsCell;
use crate::native::{
    DOM_HTML_COLLECTION_PROTO_ROOT, DOM_NODE_LIST_PROTO_ROOT, Method, apply_new_target,
    def_dom_accessor, def_dom_attribute, def_gc, install_enumerable, make_fn,
};

const HTML_NAMESPACE_URI: &str = "http://www.w3.org/1999/xhtml";

pub(crate) const N_FORMS_LABELS: u32 = 5500;
pub(crate) const N_FORMS_SELECT_LENGTH_SET: u32 = 5501;
pub(crate) const N_FORMS_SELECT_SELECTED_OPTIONS: u32 = 5502;
pub(crate) const N_FORMS_SHOW_PICKER: u32 = 5503;
pub(crate) const N_FORMS_SELECT: u32 = 5504;
pub(crate) const N_FORMS_SELECTION_START: u32 = 5505;
pub(crate) const N_FORMS_SELECTION_START_SET: u32 = 5506;
pub(crate) const N_FORMS_SELECTION_END: u32 = 5507;
pub(crate) const N_FORMS_SELECTION_END_SET: u32 = 5508;
pub(crate) const N_FORMS_SELECTION_DIRECTION: u32 = 5509;
pub(crate) const N_FORMS_SELECTION_DIRECTION_SET: u32 = 5510;
pub(crate) const N_FORMS_SET_RANGE_TEXT: u32 = 5511;
pub(crate) const N_FORMS_SET_SELECTION_RANGE: u32 = 5512;
pub(crate) const N_FORMS_METER_VALUE: u32 = 5513;
pub(crate) const N_FORMS_METER_VALUE_SET: u32 = 5514;
pub(crate) const N_FORMS_METER_MIN: u32 = 5515;
pub(crate) const N_FORMS_METER_MIN_SET: u32 = 5516;
pub(crate) const N_FORMS_METER_MAX: u32 = 5517;
pub(crate) const N_FORMS_METER_MAX_SET: u32 = 5518;
pub(crate) const N_FORMS_METER_LOW: u32 = 5519;
pub(crate) const N_FORMS_METER_LOW_SET: u32 = 5520;
pub(crate) const N_FORMS_METER_HIGH: u32 = 5521;
pub(crate) const N_FORMS_METER_HIGH_SET: u32 = 5522;
pub(crate) const N_FORMS_METER_OPTIMUM: u32 = 5523;
pub(crate) const N_FORMS_METER_OPTIMUM_SET: u32 = 5524;
pub(crate) const N_FORMS_PROGRESS_POSITION: u32 = 5525;
pub(crate) const N_FORMS_DATALIST_OPTIONS: u32 = 5526;
pub(crate) const N_FORMS_DETAILS_NAME: u32 = 5527;
pub(crate) const N_FORMS_DETAILS_NAME_SET: u32 = 5528;
pub(crate) const N_FORMS_OPTGROUP_DISABLED: u32 = 5529;
pub(crate) const N_FORMS_OPTGROUP_DISABLED_SET: u32 = 5530;
pub(crate) const N_FORMS_OPTGROUP_LABEL: u32 = 5531;
pub(crate) const N_FORMS_OPTGROUP_LABEL_SET: u32 = 5532;
pub(crate) const N_FORMS_OPTION_FORM: u32 = 5533;
pub(crate) const N_FORMS_LABEL_FORM: u32 = 5534;
pub(crate) const N_FORMS_LABEL_CONTROL: u32 = 5535;
pub(crate) const N_FORMS_OBJECT_FORM: u32 = 5536;
pub(crate) const N_FORMS_OBJECT_GET_SVG_DOCUMENT: u32 = 5537;
pub(crate) const N_FORMS_FIELDSET_ELEMENTS: u32 = 5538;
pub(crate) const N_FORMS_POPOVER_TARGET: u32 = 5539;
pub(crate) const N_FORMS_POPOVER_TARGET_SET: u32 = 5540;
pub(crate) const N_FORMS_COMMAND_FOR: u32 = 5541;
pub(crate) const N_FORMS_COMMAND_FOR_SET: u32 = 5542;
pub(crate) const N_FORMS_INPUT_COLOR_SPACE: u32 = 5543;
pub(crate) const N_FORMS_INPUT_COLOR_SPACE_SET: u32 = 5544;
pub(crate) const N_FORMS_INPUT_LIST: u32 = 5545;
pub(crate) const N_FORMS_MAP_NAME: u32 = 5546;
pub(crate) const N_FORMS_MAP_NAME_SET: u32 = 5547;
pub(crate) const N_FORMS_MAP_AREAS: u32 = 5548;
pub(crate) const N_FORMS_STYLE_DISABLED: u32 = 5549;
pub(crate) const N_FORMS_STYLE_DISABLED_SET: u32 = 5550;
pub(crate) const N_HTML_AUDIO_CTOR: u32 = 5551;
pub(crate) const N_FORMS_OUTPUT_FORM: u32 = 5552;

const KEY_SELECTION: &str = "formsel";

/// Whether `id` belongs to this forms extension module.
pub(crate) fn owns(id: u32) -> bool {
    (N_FORMS_LABELS..=N_FORMS_OUTPUT_FORM).contains(&id)
}

/// Dispatches the forms-extension native calls.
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
        N_FORMS_LABELS => vm.forms_labels(this),
        N_FORMS_SELECT_LENGTH_SET => vm.forms_select_length_set(this, arg(0)),
        N_FORMS_SELECT_SELECTED_OPTIONS => vm.forms_select_selected_options(this),
        N_FORMS_SHOW_PICKER => vm.forms_show_picker(this),
        N_FORMS_SELECT => vm.forms_select(this),
        N_FORMS_SELECTION_START => vm.forms_selection_bound(this, true),
        N_FORMS_SELECTION_START_SET => vm.forms_set_selection_bound(this, true, arg(0)),
        N_FORMS_SELECTION_END => vm.forms_selection_bound(this, false),
        N_FORMS_SELECTION_END_SET => vm.forms_set_selection_bound(this, false, arg(0)),
        N_FORMS_SELECTION_DIRECTION => vm.forms_selection_direction(this),
        N_FORMS_SELECTION_DIRECTION_SET => vm.forms_set_selection_direction(this, arg(0)),
        N_FORMS_SET_RANGE_TEXT => vm.forms_set_range_text(this, args),
        N_FORMS_SET_SELECTION_RANGE => vm.forms_set_selection_range(this, args),
        N_FORMS_METER_VALUE => vm.forms_meter_number(this, "value", 0.0),
        N_FORMS_METER_VALUE_SET => vm.forms_set_meter_number(this, "value", arg(0)),
        N_FORMS_METER_MIN => vm.forms_meter_number(this, "min", 0.0),
        N_FORMS_METER_MIN_SET => vm.forms_set_meter_number(this, "min", arg(0)),
        N_FORMS_METER_MAX => vm.forms_meter_number(this, "max", 1.0),
        N_FORMS_METER_MAX_SET => vm.forms_set_meter_number(this, "max", arg(0)),
        N_FORMS_METER_LOW => vm.forms_meter_number(this, "low", 0.0),
        N_FORMS_METER_LOW_SET => vm.forms_set_meter_number(this, "low", arg(0)),
        N_FORMS_METER_HIGH => vm.forms_meter_number(this, "high", 1.0),
        N_FORMS_METER_HIGH_SET => vm.forms_set_meter_number(this, "high", arg(0)),
        N_FORMS_METER_OPTIMUM => vm.forms_meter_number(this, "optimum", 0.0),
        N_FORMS_METER_OPTIMUM_SET => vm.forms_set_meter_number(this, "optimum", arg(0)),
        N_FORMS_PROGRESS_POSITION => vm.forms_progress_position(this),
        N_FORMS_DATALIST_OPTIONS => vm.forms_datalist_options(this),
        N_FORMS_DETAILS_NAME => vm.forms_string_attr(this, "details", "name"),
        N_FORMS_DETAILS_NAME_SET => vm.forms_set_string_attr(this, "details", "name", arg(0)),
        N_FORMS_OPTGROUP_DISABLED => vm.forms_bool_attr(this, "optgroup", "disabled"),
        N_FORMS_OPTGROUP_DISABLED_SET => {
            vm.forms_set_bool_attr(this, "optgroup", "disabled", arg(0))
        }
        N_FORMS_OPTGROUP_LABEL => vm.forms_string_attr(this, "optgroup", "label"),
        N_FORMS_OPTGROUP_LABEL_SET => vm.forms_set_string_attr(this, "optgroup", "label", arg(0)),
        N_FORMS_OPTION_FORM => vm.forms_option_form(this),
        N_FORMS_LABEL_FORM => vm.forms_label_form(this),
        N_FORMS_LABEL_CONTROL => vm.forms_label_control(this),
        N_FORMS_OBJECT_FORM => vm.forms_object_form(this),
        N_FORMS_OBJECT_GET_SVG_DOCUMENT => vm.forms_object_get_svg_document(this),
        N_FORMS_FIELDSET_ELEMENTS => vm.forms_fieldset_elements(this),
        N_FORMS_POPOVER_TARGET => vm.forms_element_ref_get(this, "popovertarget"),
        N_FORMS_POPOVER_TARGET_SET => vm.forms_element_ref_set(this, "popovertarget", arg(0)),
        N_FORMS_COMMAND_FOR => vm.forms_element_ref_get(this, "commandfor"),
        N_FORMS_COMMAND_FOR_SET => vm.forms_element_ref_set(this, "commandfor", arg(0)),
        N_FORMS_INPUT_COLOR_SPACE => vm.forms_input_color_space(this),
        N_FORMS_INPUT_COLOR_SPACE_SET => vm.forms_set_input_color_space(this, arg(0)),
        N_FORMS_INPUT_LIST => vm.forms_input_list(this),
        N_FORMS_MAP_NAME => vm.forms_string_attr(this, "map", "name"),
        N_FORMS_MAP_NAME_SET => vm.forms_set_string_attr(this, "map", "name", arg(0)),
        N_FORMS_MAP_AREAS => vm.forms_map_areas(this),
        N_FORMS_STYLE_DISABLED => vm.forms_style_disabled(this),
        N_FORMS_STYLE_DISABLED_SET => vm.forms_set_style_disabled(this, arg(0)),
        N_FORMS_OUTPUT_FORM => vm.forms_output_form(this),
        N_HTML_AUDIO_CTOR => vm.html_audio_constructor(args, new_target, construct),
        _ => Err(host("unknown forms extension native id")),
    }
}

/// Installs the extra form and element interface members.
#[allow(clippy::too_many_arguments)]
pub(crate) fn install<'gc>(
    scope: &mut GcScope<'gc>,
    cache: Gc<'gc, JsCell>,
    object_proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
    resolve: &dyn Fn(&str) -> Option<Gc<'gc, JsCell>>,
) -> Result<(), GcError> {
    // Labels NodeList (HTMLInputElement.labels is nullable; the rest are NodeList).
    for (interface, nullable) in [
        ("HTMLInputElement", true),
        ("HTMLTextAreaElement", false),
        ("HTMLSelectElement", false),
        ("HTMLButtonElement", false),
        ("HTMLOutputElement", false),
        ("HTMLMeterElement", false),
        ("HTMLProgressElement", false),
    ] {
        if let Some(proto) = resolve(interface) {
            let _ = nullable;
            def_dom_attribute(scope, proto, "labels", N_FORMS_LABELS, function_proto)?;
        }
    }
    if let Some(proto) = resolve("HTMLInputElement") {
        for (key, getter, setter) in [
            (
                "selectionStart",
                N_FORMS_SELECTION_START,
                Some(N_FORMS_SELECTION_START_SET),
            ),
            (
                "selectionEnd",
                N_FORMS_SELECTION_END,
                Some(N_FORMS_SELECTION_END_SET),
            ),
            (
                "selectionDirection",
                N_FORMS_SELECTION_DIRECTION,
                Some(N_FORMS_SELECTION_DIRECTION_SET),
            ),
            (
                "colorSpace",
                N_FORMS_INPUT_COLOR_SPACE,
                Some(N_FORMS_INPUT_COLOR_SPACE_SET),
            ),
            (
                "popoverTargetElement",
                N_FORMS_POPOVER_TARGET,
                Some(N_FORMS_POPOVER_TARGET_SET),
            ),
        ] {
            def_dom_accessor(scope, proto, key, getter, setter, function_proto)?;
        }
        def_dom_attribute(scope, proto, "list", N_FORMS_INPUT_LIST, function_proto)?;
        install_enumerable(
            scope,
            proto,
            object_proto,
            string_proto,
            function_proto,
            &[
                Method {
                    name: "select",
                    id: N_FORMS_SELECT,
                    length: 0,
                },
                Method {
                    name: "setRangeText",
                    id: N_FORMS_SET_RANGE_TEXT,
                    length: 1,
                },
                Method {
                    name: "setSelectionRange",
                    id: N_FORMS_SET_SELECTION_RANGE,
                    length: 2,
                },
                Method {
                    name: "showPicker",
                    id: N_FORMS_SHOW_PICKER,
                    length: 0,
                },
            ],
        )?;
    }
    if let Some(proto) = resolve("HTMLTextAreaElement") {
        for (key, getter, setter) in [
            (
                "selectionStart",
                N_FORMS_SELECTION_START,
                Some(N_FORMS_SELECTION_START_SET),
            ),
            (
                "selectionEnd",
                N_FORMS_SELECTION_END,
                Some(N_FORMS_SELECTION_END_SET),
            ),
            (
                "selectionDirection",
                N_FORMS_SELECTION_DIRECTION,
                Some(N_FORMS_SELECTION_DIRECTION_SET),
            ),
        ] {
            def_dom_accessor(scope, proto, key, getter, setter, function_proto)?;
        }
        install_enumerable(
            scope,
            proto,
            object_proto,
            string_proto,
            function_proto,
            &[
                Method {
                    name: "select",
                    id: N_FORMS_SELECT,
                    length: 0,
                },
                Method {
                    name: "setRangeText",
                    id: N_FORMS_SET_RANGE_TEXT,
                    length: 1,
                },
                Method {
                    name: "setSelectionRange",
                    id: N_FORMS_SET_SELECTION_RANGE,
                    length: 2,
                },
            ],
        )?;
    }
    if let Some(proto) = resolve("HTMLSelectElement") {
        crate::native::def_dom_accessor(
            scope,
            proto,
            "length",
            crate::native::N_DOM_SELECT_LENGTH,
            Some(N_FORMS_SELECT_LENGTH_SET),
            function_proto,
        )?;
        def_dom_attribute(
            scope,
            proto,
            "selectedOptions",
            N_FORMS_SELECT_SELECTED_OPTIONS,
            function_proto,
        )?;
        install_enumerable(
            scope,
            proto,
            object_proto,
            string_proto,
            function_proto,
            &[Method {
                name: "showPicker",
                id: N_FORMS_SHOW_PICKER,
                length: 0,
            }],
        )?;
    }
    if let Some(proto) = resolve("HTMLButtonElement") {
        for (key, getter, setter) in [
            (
                "popoverTargetElement",
                N_FORMS_POPOVER_TARGET,
                Some(N_FORMS_POPOVER_TARGET_SET),
            ),
            (
                "commandForElement",
                N_FORMS_COMMAND_FOR,
                Some(N_FORMS_COMMAND_FOR_SET),
            ),
        ] {
            def_dom_accessor(scope, proto, key, getter, setter, function_proto)?;
        }
    }
    if let Some(proto) = resolve("HTMLMeterElement") {
        for (name, getter, setter) in [
            ("value", N_FORMS_METER_VALUE, N_FORMS_METER_VALUE_SET),
            ("min", N_FORMS_METER_MIN, N_FORMS_METER_MIN_SET),
            ("max", N_FORMS_METER_MAX, N_FORMS_METER_MAX_SET),
            ("low", N_FORMS_METER_LOW, N_FORMS_METER_LOW_SET),
            ("high", N_FORMS_METER_HIGH, N_FORMS_METER_HIGH_SET),
            ("optimum", N_FORMS_METER_OPTIMUM, N_FORMS_METER_OPTIMUM_SET),
        ] {
            def_dom_accessor(scope, proto, name, getter, Some(setter), function_proto)?;
        }
    }
    if let Some(proto) = resolve("HTMLProgressElement") {
        def_dom_attribute(
            scope,
            proto,
            "position",
            N_FORMS_PROGRESS_POSITION,
            function_proto,
        )?;
    }
    if let Some(proto) = resolve("HTMLDataListElement") {
        def_dom_attribute(
            scope,
            proto,
            "options",
            N_FORMS_DATALIST_OPTIONS,
            function_proto,
        )?;
    }
    if let Some(proto) = resolve("HTMLDetailsElement") {
        def_dom_accessor(
            scope,
            proto,
            "name",
            N_FORMS_DETAILS_NAME,
            Some(N_FORMS_DETAILS_NAME_SET),
            function_proto,
        )?;
    }
    if let Some(proto) = resolve("HTMLOptGroupElement") {
        for (key, getter, setter) in [
            (
                "disabled",
                N_FORMS_OPTGROUP_DISABLED,
                Some(N_FORMS_OPTGROUP_DISABLED_SET),
            ),
            (
                "label",
                N_FORMS_OPTGROUP_LABEL,
                Some(N_FORMS_OPTGROUP_LABEL_SET),
            ),
        ] {
            def_dom_accessor(scope, proto, key, getter, setter, function_proto)?;
        }
    }
    if let Some(proto) = resolve("HTMLOptionElement") {
        def_dom_attribute(scope, proto, "form", N_FORMS_OPTION_FORM, function_proto)?;
    }
    if let Some(proto) = resolve("HTMLLabelElement") {
        def_dom_attribute(scope, proto, "form", N_FORMS_LABEL_FORM, function_proto)?;
        def_dom_attribute(
            scope,
            proto,
            "control",
            N_FORMS_LABEL_CONTROL,
            function_proto,
        )?;
    }
    if let Some(proto) = resolve("HTMLOutputElement") {
        def_dom_attribute(scope, proto, "form", N_FORMS_OUTPUT_FORM, function_proto)?;
    }
    if let Some(proto) = resolve("HTMLObjectElement") {
        def_dom_attribute(scope, proto, "form", N_FORMS_OBJECT_FORM, function_proto)?;
        install_enumerable(
            scope,
            proto,
            object_proto,
            string_proto,
            function_proto,
            &[Method {
                name: "getSVGDocument",
                id: N_FORMS_OBJECT_GET_SVG_DOCUMENT,
                length: 0,
            }],
        )?;
    }
    if let Some(proto) = resolve("HTMLFieldSetElement") {
        def_dom_attribute(
            scope,
            proto,
            "elements",
            N_FORMS_FIELDSET_ELEMENTS,
            function_proto,
        )?;
    }
    if let Some(proto) = resolve("HTMLMapElement") {
        def_dom_accessor(
            scope,
            proto,
            "name",
            N_FORMS_MAP_NAME,
            Some(N_FORMS_MAP_NAME_SET),
            function_proto,
        )?;
        def_dom_attribute(scope, proto, "areas", N_FORMS_MAP_AREAS, function_proto)?;
    }
    if let Some(proto) = resolve("HTMLStyleElement") {
        def_dom_accessor(
            scope,
            proto,
            "disabled",
            N_FORMS_STYLE_DISABLED,
            Some(N_FORMS_STYLE_DISABLED_SET),
            function_proto,
        )?;
    }
    // Global `Audio` legacy factory function (WHATWG HTML §4.8.8).
    if let Some(audio_proto) = resolve("HTMLAudioElement") {
        let audio_ctor = make_fn(scope, "Audio", 0, N_HTML_AUDIO_CTOR, function_proto, true)?;
        def_gc(
            scope,
            audio_ctor,
            "prototype",
            audio_proto,
            false,
            false,
            false,
        )?;
        let global = scope.handle_from_named_root::<JsCell>("global")?;
        def_gc(scope, global, "Audio", audio_ctor, true, false, true)?;
    }
    let _ = cache;
    Ok(())
}

impl<'gc> Interp<'gc> {
    fn forms_element(&mut self, this: Val<'gc>, allowed: &[&str]) -> Result<u64, Fail<'gc>> {
        let handle = self.dom_element_handle(this)?;
        let namespace = self.dom_host_call(|host| host.namespace_uri(handle))?;
        if namespace.as_deref() != Some(HTML_NAMESPACE_URI) {
            return Err(self.type_error("Illegal invocation"));
        }
        let name = self.dom_host_call(|host| host.local_name(handle))?;
        if !allowed.contains(&name.as_str()) {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(handle)
    }

    fn forms_attr(&mut self, handle: u64, name: &str) -> Result<Option<String>, Fail<'gc>> {
        self.dom_host_call(|host| host.get_attribute_ns(handle, None, name))
    }

    fn forms_set_attr(&mut self, handle: u64, name: &str, value: &str) -> Result<(), Fail<'gc>> {
        self.dom_host_call(|host| host.set_attribute_ns(handle, None, name, value))
    }

    fn forms_string_attr(
        &mut self,
        this: Val<'gc>,
        tag: &str,
        attr: &str,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.forms_element(this, &[tag])?;
        let value = self.forms_attr(handle, attr)?.unwrap_or_default();
        self.new_string(&value)
    }

    fn forms_set_string_attr(
        &mut self,
        this: Val<'gc>,
        tag: &str,
        attr: &str,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.forms_element(this, &[tag])?;
        let text = self.to_string(value)?;
        self.forms_set_attr(handle, attr, &text)?;
        Ok(Val::undef())
    }

    fn forms_bool_attr(
        &mut self,
        this: Val<'gc>,
        tag: &str,
        attr: &str,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.forms_element(this, &[tag])?;
        Ok(Val::bool(self.forms_attr(handle, attr)?.is_some()))
    }

    fn forms_set_bool_attr(
        &mut self,
        this: Val<'gc>,
        tag: &str,
        attr: &str,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.forms_element(this, &[tag])?;
        let on = self.to_boolean(value)?;
        if on {
            self.forms_set_attr(handle, attr, "")?;
        } else {
            self.dom_host_call(|host| host.remove_attribute_ns(handle, None, attr))?;
        }
        Ok(Val::undef())
    }

    /// All HTML `label` elements associated with `control`, in tree order.
    fn forms_label_handles(&mut self, control: u64) -> Result<Vec<u64>, Fail<'gc>> {
        let control_id = self.forms_attr(control, "id")?.unwrap_or_default();
        let document = self.dom_document_of(control)?;
        let root = self.dom_host_call(|host| Ok(host.handle_of_document()))?;
        let tree_root = if document == root { root } else { document };
        let mut labels = Vec::new();
        let mut stack = self.dom_host_call(|host| host.child_nodes(tree_root))?;
        stack.reverse();
        let mut visited = HashSet::new();
        while let Some(node) = stack.pop() {
            if !visited.insert(node) {
                continue;
            }
            if self.dom_host_call(|host| host.node_type(node))? == 1 {
                let ns = self.dom_host_call(|host| host.namespace_uri(node))?;
                let local = self.dom_host_call(|host| host.local_name(node))?;
                if ns.as_deref() == Some(HTML_NAMESPACE_URI) && local == "label" {
                    let for_attr = self.forms_attr(node, "for")?.unwrap_or_default();
                    let associated = if !for_attr.is_empty() {
                        !control_id.is_empty() && for_attr == control_id
                    } else {
                        self.dom_host_call(|host| host.contains(node, control))?
                    };
                    if associated {
                        labels.push(node);
                    }
                }
            }
            let mut children = self.dom_host_call(|host| host.child_nodes(node))?;
            children.reverse();
            stack.extend(children);
        }
        Ok(labels)
    }

    fn forms_labels(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.forms_element(
            this,
            &[
                "input", "textarea", "select", "button", "output", "meter", "progress",
            ],
        )?;
        let namespace = self.dom_host_call(|host| host.namespace_uri(handle))?;
        if namespace.as_deref() != Some(HTML_NAMESPACE_URI) {
            return Err(self.type_error("Illegal invocation"));
        }
        let local = self.dom_host_call(|host| host.local_name(handle))?;
        if local == "input" {
            let kind = self
                .forms_attr(handle, "type")?
                .unwrap_or_default()
                .to_ascii_lowercase();
            if kind == "hidden" {
                return Ok(Val::null());
            }
        }
        self.dom_versioned_collection(handle, "labels", |vm| {
            let labels = vm.forms_label_handles(handle)?;
            vm.dom_collection(&labels, DOM_NODE_LIST_PROTO_ROOT, 0)
        })
    }

    fn forms_select_length_set(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let select = self.forms_element(this, &["select"])?;
        let new_len = self.dom_unsigned_long(value)?;
        self.forms_set_select_length_handle(select, new_len)?;
        Ok(Val::undef())
    }

    /// Resizes a `select`'s option list to `new_len` (WHATWG HTML §4.10.7).
    pub(crate) fn forms_set_select_length_handle(
        &mut self,
        select: u64,
        new_len: u32,
    ) -> Result<(), Fail<'gc>> {
        let document = self.dom_document_of(select)?;
        // Collect options in the select's option list.
        let mut options = Vec::new();
        let mut stack = self.dom_host_call(|host| host.child_nodes(select))?;
        stack.reverse();
        while let Some(node) = stack.pop() {
            if self.dom_host_call(|host| host.node_type(node))? != 1 {
                continue;
            }
            let ns = self.dom_host_call(|host| host.namespace_uri(node))?;
            if ns.as_deref() != Some(HTML_NAMESPACE_URI) {
                continue;
            }
            let local = self.dom_host_call(|host| host.local_name(node))?;
            if local == "option" {
                options.push(node);
            } else if local != "select" {
                let mut children = self.dom_host_call(|host| host.child_nodes(node))?;
                children.reverse();
                stack.extend(children);
            }
        }
        let current = u32::try_from(options.len()).unwrap_or(u32::MAX);
        if new_len > current {
            for _ in current..new_len {
                let option =
                    self.dom_host_call(|host| host.create_element_in(document, "option"))?;
                self.dom_host_call(|host| host.append_child(select, option))?;
            }
        } else if new_len < current {
            for option in options.into_iter().skip(new_len as usize).rev() {
                if let Some(parent) = self.dom_host_call(|host| host.parent(option))? {
                    self.dom_host_call(|host| host.remove_child(parent, option))?;
                }
            }
        }
        Ok(())
    }

    fn forms_select_selected_options(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let select = self.forms_element(this, &["select"])?;
        let selected = self.dom_host_call(|host| host.selected_options(select))?;
        self.dom_collection(&selected, DOM_HTML_COLLECTION_PROTO_ROOT, 1)
    }

    fn forms_show_picker(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let _ = self.forms_element(this, &["input", "select"])?;
        // No transient user activation exists in this headless host, so the
        // picker algorithm rejects exactly as browsers do without a gesture.
        Err(self.dom_exception(
            "NotAllowedError",
            "showPicker() requires a transient user activation",
        ))
    }

    fn forms_selection_receiver(&mut self, this: Val<'gc>) -> Result<(u64, bool), Fail<'gc>> {
        let handle = self.forms_element(this, &["input", "textarea"])?;
        let local = self.dom_host_call(|host| host.local_name(handle))?;
        if local == "textarea" {
            return Ok((handle, true));
        }
        let kind = self
            .forms_attr(handle, "type")?
            .unwrap_or_else(|| "text".to_owned())
            .to_ascii_lowercase();
        let supported = matches!(
            kind.as_str(),
            "text" | "search" | "tel" | "url" | "password"
        );
        Ok((handle, supported))
    }

    fn forms_control_utf16(&mut self, handle: u64) -> Result<Vec<u16>, Fail<'gc>> {
        let value = self.dom_host_call(|host| host.control_value(handle))?;
        Ok(value.encode_utf16().collect())
    }

    fn forms_selection_cached(
        &mut self,
        handle: u64,
    ) -> Result<Option<(u32, u32, String)>, Fail<'gc>> {
        let cache = self.dom_cache_value()?;
        let key = format!("{KEY_SELECTION}{handle}");
        let state = self.get_str(cache, &key)?;
        if self.is_undefined(state) || self.is_null(state) {
            return Ok(None);
        }
        let start_v = self.get_str(state, "start")?;
        let start = self.to_integer(start_v)?;
        let end_v = self.get_str(state, "end")?;
        let end = self.to_integer(end_v)?;
        let direction_v = self.get_str(state, "direction")?;
        let direction = self.to_string(direction_v)?;
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let start = start.max(0.0).trunc() as u32;
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let end = end.max(0.0).trunc() as u32;
        Ok(Some((start, end, direction)))
    }

    /// Writes a control's value for script and, when the value changed, puts
    /// a recorded selection back at the end.
    ///
    /// Spec: WHATWG HTML §4.10.5.4, the `value` IDL attribute setter.
    pub(super) fn forms_set_value_from_script(
        &mut self,
        handle: u64,
        text: &str,
    ) -> Result<(), Fail<'gc>> {
        if self.forms_selection_cached(handle)?.is_none() {
            return self.dom_host_call(|host| host.set_control_value(handle, text));
        }
        let before = self.dom_host_call(|host| host.sanitized_control_value(handle))?;
        self.dom_host_call(|host| host.set_control_value(handle, text))?;
        let after = self.dom_host_call(|host| host.sanitized_control_value(handle))?;
        if before != after {
            let end = u32::try_from(self.forms_control_utf16(handle)?.len()).unwrap_or(u32::MAX);
            self.forms_store_selection(handle, end, end, "none")?;
        }
        Ok(())
    }

    /// The selection a user's next keystroke replaces, in UTF-16 units.
    pub(crate) fn forms_user_selection(
        &mut self,
        handle: u64,
    ) -> Result<Option<(u32, u32, bool)>, Fail<'gc>> {
        Ok(self
            .forms_selection_cached(handle)?
            .map(|(start, end, direction)| (start, end, direction == "backward")))
    }

    /// Records the selection left by a user edit or caret key.
    pub(crate) fn forms_set_user_selection(
        &mut self,
        handle: u64,
        start: u32,
        end: u32,
        backward: bool,
    ) -> Result<(), Fail<'gc>> {
        let direction = match (start == end, backward) {
            (true, _) => "none",
            (false, true) => "backward",
            (false, false) => "forward",
        };
        self.forms_store_selection(handle, start, end, direction)
    }

    fn forms_selection_state(&mut self, handle: u64) -> Result<(u32, u32, String), Fail<'gc>> {
        let len = u32::try_from(self.forms_control_utf16(handle)?.len()).unwrap_or(u32::MAX);
        if let Some((start, end, direction)) = self.forms_selection_cached(handle)? {
            return Ok((start.min(len), end.min(len), direction));
        }
        Ok((len, len, "none".to_owned()))
    }

    fn forms_store_selection(
        &mut self,
        handle: u64,
        start: u32,
        end: u32,
        direction: &str,
    ) -> Result<(), Fail<'gc>> {
        let cache = self.dom_cache_value()?;
        let key = format!("{KEY_SELECTION}{handle}");
        let state = self.new_object()?;
        self.create_data_str(state, "start", Val::number(f64::from(start)))?;
        self.create_data_str(state, "end", Val::number(f64::from(end)))?;
        let dir = self.new_string(direction)?;
        self.create_data_str(state, "direction", dir)?;
        self.set_str(cache, &key, state, true)?;
        Ok(())
    }

    fn forms_selection_bound(
        &mut self,
        this: Val<'gc>,
        start: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let (handle, supported) = self.forms_selection_receiver(this)?;
        if !supported {
            return Ok(Val::null());
        }
        let (s, e, _) = self.forms_selection_state(handle)?;
        Ok(Val::number(f64::from(if start { s } else { e })))
    }

    fn forms_set_selection_bound(
        &mut self,
        this: Val<'gc>,
        start_bound: bool,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let (handle, supported) = self.forms_selection_receiver(this)?;
        if !supported {
            return Err(self.dom_exception(
                "InvalidStateError",
                "the input type does not support selection",
            ));
        }
        let len = u32::try_from(self.forms_control_utf16(handle)?.len()).unwrap_or(u32::MAX);
        let raw = self.dom_unsigned_long(value)?.min(len);
        let (mut s, mut e, direction) = self.forms_selection_state(handle)?;
        if start_bound {
            s = raw;
            if s > e {
                e = s;
            }
        } else {
            e = raw;
            if e < s {
                s = e;
            }
        }
        self.forms_store_selection(handle, s, e, &direction)?;
        Ok(Val::undef())
    }

    fn forms_selection_direction(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let (handle, supported) = self.forms_selection_receiver(this)?;
        if !supported {
            return Ok(Val::null());
        }
        let (_, _, direction) = self.forms_selection_state(handle)?;
        self.new_string(&direction)
    }

    fn forms_set_selection_direction(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let (handle, supported) = self.forms_selection_receiver(this)?;
        if !supported {
            return Err(self.dom_exception(
                "InvalidStateError",
                "the input type does not support selection",
            ));
        }
        let direction = if self.is_null(value) || self.is_undefined(value) {
            "none".to_owned()
        } else {
            let text = self.to_string(value)?;
            if matches!(text.as_str(), "forward" | "backward" | "none") {
                text
            } else {
                "none".to_owned()
            }
        };
        let (s, e, _) = self.forms_selection_state(handle)?;
        self.forms_store_selection(handle, s, e, &direction)?;
        Ok(Val::undef())
    }

    fn forms_select(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let (handle, supported) = self.forms_selection_receiver(this)?;
        if !supported {
            return Ok(Val::undef());
        }
        let len = u32::try_from(self.forms_control_utf16(handle)?.len()).unwrap_or(u32::MAX);
        self.forms_store_selection(handle, 0, len, "none")?;
        Ok(Val::undef())
    }

    fn forms_set_selection_range(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let (handle, supported) = self.forms_selection_receiver(this)?;
        if args.len() < 2 {
            return Err(self.type_error(&format!(
                "2 arguments required, but only {} present",
                args.len()
            )));
        }
        if !supported {
            return Err(self.dom_exception(
                "InvalidStateError",
                "the input type does not support selection",
            ));
        }
        let len = u32::try_from(self.forms_control_utf16(handle)?.len()).unwrap_or(u32::MAX);
        let mut start = self.dom_unsigned_long(args[0])?.min(len);
        let mut end = self.dom_unsigned_long(args[1])?.min(len);
        if start > end {
            std::mem::swap(&mut start, &mut end);
        }
        let direction = match args.get(2).copied() {
            Some(v) if !self.is_undefined(v) => {
                let text = self.to_string(v)?;
                if matches!(text.as_str(), "forward" | "backward" | "none") {
                    text
                } else {
                    "none".to_owned()
                }
            }
            _ => "none".to_owned(),
        };
        self.forms_store_selection(handle, start, end, &direction)?;
        Ok(Val::undef())
    }

    fn forms_set_range_text(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let (handle, supported) = self.forms_selection_receiver(this)?;
        if args.is_empty() {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        if !supported {
            return Err(self.dom_exception(
                "InvalidStateError",
                "the input type does not support selection",
            ));
        }
        let replacement = self.to_string(args[0])?.encode_utf16().collect::<Vec<_>>();
        let value = self.forms_control_utf16(handle)?;
        let len = u32::try_from(value.len()).unwrap_or(u32::MAX);
        let (start, end, mode) = if args.len() == 1 {
            let (s, e, _) = self.forms_selection_state(handle)?;
            (s, e, "preserve".to_owned())
        } else if args.len() >= 3 {
            let start = self.dom_unsigned_long(args[1])?;
            let end = self.dom_unsigned_long(args[2])?;
            let mode = match args.get(3).copied() {
                Some(v) if !self.is_undefined(v) => {
                    let text = self.to_string(v)?;
                    if !matches!(text.as_str(), "select" | "start" | "end" | "preserve") {
                        return Err(self.type_error(
                            "selectionMode must be 'select', 'start', 'end', or 'preserve'",
                        ));
                    }
                    text
                }
                _ => "preserve".to_owned(),
            };
            (start, end, mode)
        } else {
            return Err(self.type_error("2 arguments provided where 1 or at least 3 are required"));
        };
        if start > end || end > len {
            return Err(self.dom_exception(
                "IndexSizeError",
                "start/end range is outside the control value",
            ));
        }
        let (old_start, old_end, _) = self.forms_selection_state(handle)?;
        let replacement_len = u32::try_from(replacement.len()).unwrap_or(u32::MAX);
        let mut updated = Vec::with_capacity(
            value
                .len()
                .saturating_sub((end - start) as usize)
                .saturating_add(replacement.len()),
        );
        updated.extend_from_slice(&value[..start as usize]);
        updated.extend_from_slice(&replacement);
        updated.extend_from_slice(&value[end as usize..]);
        let new_value = String::from_utf16_lossy(&updated);
        self.dom_host_call(|host| host.set_control_value(handle, &new_value))?;
        let delta = i64::from(replacement_len) - i64::from(end - start);
        let (new_start, new_end) = match mode.as_str() {
            "select" => (start, start + replacement_len),
            "start" => (start, start),
            "end" => (start + replacement_len, start + replacement_len),
            _ => {
                if old_end <= start {
                    (old_start, old_end)
                } else if old_start >= end {
                    (
                        u32::try_from((i64::from(old_start) + delta).max(0)).unwrap_or(0),
                        u32::try_from((i64::from(old_end) + delta).max(0)).unwrap_or(0),
                    )
                } else {
                    (start + replacement_len, start + replacement_len)
                }
            }
        };
        let new_len = u32::try_from(updated.len()).unwrap_or(u32::MAX);
        self.forms_store_selection(handle, new_start.min(new_len), new_end.min(new_len), "none")?;
        Ok(Val::undef())
    }

    fn forms_attr_double(
        &mut self,
        handle: u64,
        name: &str,
        default: f64,
    ) -> Result<f64, Fail<'gc>> {
        let Some(raw) = self.forms_attr(handle, name)? else {
            return Ok(default);
        };
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Ok(default);
        }
        Ok(trimmed
            .parse::<f64>()
            .ok()
            .filter(|v| v.is_finite())
            .unwrap_or(default))
    }

    fn forms_meter_number(
        &mut self,
        this: Val<'gc>,
        name: &str,
        default: f64,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.forms_element(this, &["meter"])?;
        let value = self.forms_attr_double(handle, name, default)?;
        Ok(Val::number(value))
    }

    fn forms_set_meter_number(
        &mut self,
        this: Val<'gc>,
        name: &str,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.forms_element(this, &["meter"])?;
        let number = self.to_number(value)?;
        if !number.is_finite() {
            return Err(self.type_error("The provided value is non-finite"));
        }
        self.forms_set_attr(handle, name, &format_double(number))?;
        Ok(Val::undef())
    }

    fn forms_progress_position(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.forms_element(this, &["progress"])?;
        let Some(raw_value) = self.forms_attr(handle, "value")? else {
            return Ok(Val::number(-1.0));
        };
        let value = raw_value
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|v| v.is_finite())
            .unwrap_or(0.0);
        let max = self.forms_attr_double(handle, "max", 1.0)?;
        let max = if max > 0.0 { max } else { 1.0 };
        let position = (value / max).clamp(0.0, 1.0);
        Ok(Val::number(position))
    }

    fn forms_descendants(
        &mut self,
        root: u64,
        filter: impl Fn(&str) -> bool,
    ) -> Result<Vec<u64>, Fail<'gc>> {
        let mut found = Vec::new();
        let mut stack = self.dom_host_call(|host| host.child_nodes(root))?;
        stack.reverse();
        let mut seen = HashSet::new();
        while let Some(node) = stack.pop() {
            if !seen.insert(node) {
                continue;
            }
            if self.dom_host_call(|host| host.node_type(node))? == 1 {
                let ns = self.dom_host_call(|host| host.namespace_uri(node))?;
                let local = self.dom_host_call(|host| host.local_name(node))?;
                if ns.as_deref() == Some(HTML_NAMESPACE_URI) && filter(&local) {
                    found.push(node);
                }
            }
            let mut children = self.dom_host_call(|host| host.child_nodes(node))?;
            children.reverse();
            stack.extend(children);
        }
        Ok(found)
    }

    fn forms_datalist_options(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let datalist = self.forms_element(this, &["datalist"])?;
        self.dom_versioned_collection(datalist, "datalist", |vm| {
            let options = vm.forms_descendants(datalist, |local| local == "option")?;
            vm.dom_collection(&options, DOM_HTML_COLLECTION_PROTO_ROOT, 1)
        })
    }

    fn forms_option_form(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let option = self.forms_element(this, &["option"])?;
        let mut cursor = self.dom_host_call(|host| host.parent(option))?;
        while let Some(node) = cursor {
            if self.dom_host_call(|host| host.node_type(node))? == 1 {
                let ns = self.dom_host_call(|host| host.namespace_uri(node))?;
                let local = self.dom_host_call(|host| host.local_name(node))?;
                if ns.as_deref() == Some(HTML_NAMESPACE_URI) && local == "select" {
                    return match self.dom_host_call(|host| host.form_owner(node))? {
                        Some(form) => self.dom_wrap(form),
                        None => Ok(Val::null()),
                    };
                }
            }
            cursor = self.dom_host_call(|host| host.parent(node))?;
        }
        Ok(Val::null())
    }

    fn forms_label_control_handle(&mut self, label: u64) -> Result<Option<u64>, Fail<'gc>> {
        let for_attr = self.forms_attr(label, "for")?.unwrap_or_default();
        if !for_attr.is_empty() {
            let document = self.dom_document_of(label)?;
            let Some(control) =
                self.dom_host_call(|host| host.get_element_by_id_in(document, &for_attr))?
            else {
                return Ok(None);
            };
            if self.forms_is_labelable(control)? {
                return Ok(Some(control));
            }
            return Ok(None);
        }
        let descendants = self.forms_descendants(label, |_| true)?;
        for node in descendants {
            if self.forms_is_labelable(node)? {
                return Ok(Some(node));
            }
        }
        Ok(None)
    }

    fn forms_is_labelable(&mut self, node: u64) -> Result<bool, Fail<'gc>> {
        if self.dom_host_call(|host| host.node_type(node))? != 1 {
            return Ok(false);
        }
        let ns = self.dom_host_call(|host| host.namespace_uri(node))?;
        if ns.as_deref() != Some(HTML_NAMESPACE_URI) {
            return Ok(false);
        }
        let local = self.dom_host_call(|host| host.local_name(node))?;
        Ok(matches!(
            local.as_str(),
            "button" | "input" | "meter" | "output" | "progress" | "select" | "textarea"
        ) && !(local == "input"
            && self
                .forms_attr(node, "type")?
                .unwrap_or_default()
                .eq_ignore_ascii_case("hidden")))
    }

    fn forms_label_control(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let label = self.forms_element(this, &["label"])?;
        match self.forms_label_control_handle(label)? {
            Some(handle) => self.dom_wrap(handle),
            None => Ok(Val::null()),
        }
    }

    fn forms_label_form(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let label = self.forms_element(this, &["label"])?;
        let Some(control) = self.forms_label_control_handle(label)? else {
            return Ok(Val::null());
        };
        match self.dom_host_call(|host| host.form_owner(control))? {
            Some(form) => self.dom_wrap(form),
            None => Ok(Val::null()),
        }
    }

    fn forms_output_form(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let output = self.forms_element(this, &["output"])?;
        match self.dom_host_call(|host| host.form_owner(output))? {
            Some(form) => self.dom_wrap(form),
            None => Ok(Val::null()),
        }
    }

    fn forms_object_form(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let object = self.forms_element(this, &["object"])?;
        match self.dom_host_call(|host| host.form_owner(object))? {
            Some(form) => self.dom_wrap(form),
            None => Ok(Val::null()),
        }
    }

    fn forms_object_get_svg_document(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let object = self.forms_element(this, &["object"])?;
        let Some(document) = self.dom_host_call(|host| host.content_document(object))? else {
            return Ok(Val::null());
        };
        let content_type = self.dom_host_call(|host| host.document_content_type(document))?;
        if content_type == "image/svg+xml" {
            self.dom_wrap(document)
        } else {
            Ok(Val::null())
        }
    }

    fn forms_fieldset_elements(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let fieldset = self.forms_element(this, &["fieldset"])?;
        self.dom_versioned_collection(fieldset, "fieldset", |vm| {
            let controls = vm.forms_descendants(fieldset, |local| {
                matches!(
                    local,
                    "button" | "fieldset" | "input" | "object" | "output" | "select" | "textarea"
                )
            })?;
            vm.dom_collection(&controls, DOM_HTML_COLLECTION_PROTO_ROOT, 1)
        })
    }

    fn forms_related_root(&mut self, node: u64) -> Result<u64, Fail<'gc>> {
        let document = self.dom_document_of(node)?;
        let primary = self.dom_host_call(|host| Ok(host.handle_of_document()))?;
        if document == primary {
            Ok(primary)
        } else {
            Ok(document)
        }
    }

    fn forms_element_ref_get(&mut self, this: Val<'gc>, attr: &str) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.forms_element(this, &["input", "button"])?;
        let Some(id) = self.forms_attr(handle, attr)? else {
            return Ok(Val::null());
        };
        if id.is_empty() {
            return Ok(Val::null());
        }
        let root = self.forms_related_root(handle)?;
        match self.dom_host_call(|host| host.get_element_by_id_in(root, &id))? {
            Some(element) => self.dom_wrap(element),
            None => Ok(Val::null()),
        }
    }

    fn forms_element_ref_set(
        &mut self,
        this: Val<'gc>,
        attr: &str,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.forms_element(this, &["input", "button"])?;
        if self.is_null(value) || self.is_undefined(value) {
            self.dom_host_call(|host| host.remove_attribute_ns(handle, None, attr))?;
            return Ok(Val::undef());
        }
        let element = self.dom_node_argument(value)?;
        if self.dom_host_call(|host| host.node_type(element))? != 1 {
            return Err(self.type_error("The provided value is not an Element"));
        }
        let id = self.forms_attr(element, "id")?.unwrap_or_default();
        if id.is_empty() {
            self.dom_host_call(|host| host.remove_attribute_ns(handle, None, attr))?;
        } else {
            self.forms_set_attr(handle, attr, &id)?;
        }
        Ok(Val::undef())
    }

    fn forms_input_color_space(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.forms_element(this, &["input"])?;
        let raw = self.forms_attr(handle, "colorspace")?.unwrap_or_default();
        let normalized = if raw.eq_ignore_ascii_case("display-p3") {
            "display-p3"
        } else {
            "limited-srgb"
        };
        self.new_string(normalized)
    }

    fn forms_set_input_color_space(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.forms_element(this, &["input"])?;
        let text = self.to_string(value)?;
        self.forms_set_attr(handle, "colorspace", &text)?;
        Ok(Val::undef())
    }

    fn forms_input_list(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.forms_element(this, &["input"])?;
        let Some(id) = self.forms_attr(handle, "list")? else {
            return Ok(Val::null());
        };
        if id.is_empty() {
            return Ok(Val::null());
        }
        let root = self.forms_related_root(handle)?;
        let Some(found) = self.dom_host_call(|host| host.get_element_by_id_in(root, &id))? else {
            return Ok(Val::null());
        };
        if self.dom_host_call(|host| host.node_type(found))? != 1 {
            return Ok(Val::null());
        }
        let ns = self.dom_host_call(|host| host.namespace_uri(found))?;
        let local = self.dom_host_call(|host| host.local_name(found))?;
        if ns.as_deref() == Some(HTML_NAMESPACE_URI) && local == "datalist" {
            self.dom_wrap(found)
        } else {
            Ok(Val::null())
        }
    }

    fn forms_map_areas(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let map = self.forms_element(this, &["map"])?;
        self.dom_versioned_collection(map, "areas", |vm| {
            let areas = vm.forms_descendants(map, |local| local == "area")?;
            vm.dom_collection(&areas, DOM_HTML_COLLECTION_PROTO_ROOT, 1)
        })
    }

    fn forms_style_disabled(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.forms_element(this, &["style"])?;
        match self.dom_host_call(|host| host.style_sheet_disabled(handle)) {
            Ok(Some(disabled)) => Ok(Val::bool(disabled)),
            Ok(None) => Ok(Val::bool(false)),
            Err(fail) => Err(fail),
        }
    }

    fn forms_set_style_disabled(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.forms_element(this, &["style"])?;
        let disabled = self.to_boolean(value)?;
        let _ = self.dom_host_call(|host| host.set_style_sheet_disabled(handle, disabled));
        Ok(Val::undef())
    }

    fn html_audio_constructor(
        &mut self,
        args: &[Val<'gc>],
        new_target: Val<'gc>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !construct {
            return Err(
                self.type_error("Failed to construct 'Audio': Please use the 'new' operator")
            );
        }
        let document = self.dom_host_call(|host| Ok(host.handle_of_document()))?;
        let handle = self.dom_host_call(|host| host.create_element_in(document, "audio"))?;
        if let Some(&value) = args.first()
            && !self.is_undefined(value)
        {
            let src = self.to_string(value)?;
            self.forms_set_attr(handle, "src", &src)?;
        }
        let wrapped = self.dom_wrap(handle)?;
        apply_new_target(self, wrapped, new_target)
    }
}

fn format_double(value: f64) -> String {
    if value == value.trunc() && value.abs() < 1e15 {
        format!("{}", value as i64)
    } else {
        format!("{value}")
    }
}
