//! Small remaining HTML interface members: `FileList`, `HTMLInputElement`
//! files/numeric value APIs, `HTMLImageElement` decode state,
//! `HTMLVideoElement` intrinsic size, `HTMLLegendElement.form`, and
//! `HTMLScriptElement` text/supports members.
//!
//! Spec: WHATWG HTML §4.10.5 (`HTMLInputElement`), §4.8.4
//! (`HTMLImageElement`), §4.8.8 (`HTMLVideoElement`), §4.10.14
//! (`HTMLLegendElement`), and §4.12.1 (`HTMLScriptElement`), plus W3C File API
//! §5.1 (`FileList`).

use ae_gc::{Gc, GcError, GcScope};

use super::exec_run::fail_gc;
use super::{Fail, Interp, PKey, Val, host};
use crate::cell::{JsCell, KIND_ORDINARY};
use crate::native::{
    N_DOM_TEXT_CONTENT, N_DOM_TEXT_CONTENT_SET, def_dom_accessor, def_dom_attribute, def_gc,
    def_interface, make_fn, ordinary, set_proto,
};

const HTML_NAMESPACE_URI: &str = "http://www.w3.org/1999/xhtml";
const KEY_FILE_LIST_PROTO: &str = "misc.fileList.proto";

pub(crate) const N_MISC_FILELIST_LENGTH: u32 = 6200;
pub(crate) const N_MISC_FILELIST_ITEM: u32 = 6201;
pub(crate) const N_MISC_INPUT_FILES: u32 = 6202;
pub(crate) const N_MISC_INPUT_FILES_SET: u32 = 6203;
pub(crate) const N_MISC_INPUT_VALUE_AS_DATE: u32 = 6204;
pub(crate) const N_MISC_INPUT_VALUE_AS_DATE_SET: u32 = 6205;
pub(crate) const N_MISC_INPUT_VALUE_AS_NUMBER: u32 = 6206;
pub(crate) const N_MISC_INPUT_VALUE_AS_NUMBER_SET: u32 = 6207;
pub(crate) const N_MISC_INPUT_STEP_UP: u32 = 6208;
pub(crate) const N_MISC_INPUT_STEP_DOWN: u32 = 6209;
pub(crate) const N_MISC_IMAGE_NATURAL_WIDTH: u32 = 6210;
pub(crate) const N_MISC_IMAGE_NATURAL_HEIGHT: u32 = 6211;
pub(crate) const N_MISC_IMAGE_COMPLETE: u32 = 6212;
pub(crate) const N_MISC_IMAGE_DECODE: u32 = 6213;
pub(crate) const N_MISC_VIDEO_WIDTH: u32 = 6214;
pub(crate) const N_MISC_VIDEO_HEIGHT: u32 = 6215;
pub(crate) const N_MISC_LEGEND_FORM: u32 = 6216;
pub(crate) const N_MISC_SCRIPT_INNER_TEXT: u32 = 6217;
pub(crate) const N_MISC_SCRIPT_INNER_TEXT_SET: u32 = 6218;
pub(crate) const N_MISC_SCRIPT_TEXT: u32 = 6219;
pub(crate) const N_MISC_SCRIPT_TEXT_SET: u32 = 6220;
pub(crate) const N_MISC_SCRIPT_SUPPORTS: u32 = 6221;

/// Whether `id` belongs to this miscellaneous HTML module.
pub(crate) fn owns(id: u32) -> bool {
    (N_MISC_FILELIST_LENGTH..=N_MISC_SCRIPT_SUPPORTS).contains(&id)
}

/// Dispatches miscellaneous HTML natives.
pub(crate) fn call<'gc>(
    vm: &mut Interp<'gc>,
    id: u32,
    this: Val<'gc>,
    args: &[Val<'gc>],
) -> Result<Val<'gc>, Fail<'gc>> {
    let arg = |index: usize| args.get(index).copied().unwrap_or_else(Val::undef);
    match id {
        N_MISC_FILELIST_LENGTH => vm.file_list_length(this),
        N_MISC_FILELIST_ITEM => vm.file_list_item(this, arg(0)),
        N_MISC_INPUT_FILES => vm.input_files(this),
        N_MISC_INPUT_FILES_SET => vm.input_set_files(this, arg(0)),
        N_MISC_INPUT_VALUE_AS_DATE => vm.input_value_as_date(this),
        N_MISC_INPUT_VALUE_AS_DATE_SET => vm.input_set_value_as_date(this, arg(0)),
        N_MISC_INPUT_VALUE_AS_NUMBER => vm.input_value_as_number(this),
        N_MISC_INPUT_VALUE_AS_NUMBER_SET => vm.input_set_value_as_number(this, arg(0)),
        N_MISC_INPUT_STEP_UP => vm.input_step(this, arg(0), args.len(), true),
        N_MISC_INPUT_STEP_DOWN => vm.input_step(this, arg(0), args.len(), false),
        N_MISC_IMAGE_NATURAL_WIDTH | N_MISC_IMAGE_NATURAL_HEIGHT => {
            let _ = vm.html_local_checked(this, "img")?;
            Ok(Val::number(0.0))
        }
        N_MISC_IMAGE_COMPLETE => vm.image_complete(this),
        N_MISC_IMAGE_DECODE => vm.image_decode(this),
        N_MISC_VIDEO_WIDTH | N_MISC_VIDEO_HEIGHT => {
            let _ = vm.html_local_checked(this, "video")?;
            Ok(Val::number(0.0))
        }
        N_MISC_LEGEND_FORM => vm.legend_form(this),
        N_MISC_SCRIPT_INNER_TEXT | N_MISC_SCRIPT_TEXT => vm.script_text(this),
        N_MISC_SCRIPT_INNER_TEXT_SET | N_MISC_SCRIPT_TEXT_SET => vm.script_set_text(this, arg(0)),
        N_MISC_SCRIPT_SUPPORTS => vm.script_supports(arg(0), args.len()),
        _ => Err(host("unknown miscellaneous HTML native id")),
    }
}

/// Installs the miscellaneous interface members.
#[allow(clippy::too_many_arguments)]
pub(crate) fn install<'gc>(
    scope: &mut GcScope<'gc>,
    global: Gc<'gc, JsCell>,
    cache: Gc<'gc, JsCell>,
    input_proto: Option<Gc<'gc, JsCell>>,
    image_proto: Option<Gc<'gc, JsCell>>,
    video_proto: Option<Gc<'gc, JsCell>>,
    legend_proto: Option<Gc<'gc, JsCell>>,
    script_proto: Option<Gc<'gc, JsCell>>,
    script_ctor: Option<Gc<'gc, JsCell>>,
    object_proto: Gc<'gc, JsCell>,
    _string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
) -> Result<(), GcError> {
    let file_list_proto = ordinary(scope)?;
    set_proto(scope, file_list_proto, object_proto)?;
    def_dom_attribute(
        scope,
        file_list_proto,
        "length",
        N_MISC_FILELIST_LENGTH,
        function_proto,
    )?;
    let item_fn = make_fn(
        scope,
        "item",
        1,
        N_MISC_FILELIST_ITEM,
        function_proto,
        false,
    )?;
    def_gc(scope, file_list_proto, "item", item_fn, true, true, true)?;
    let file_list_ctor = def_interface(scope, "FileList", file_list_proto, function_proto, None)?;
    def_gc(scope, global, "FileList", file_list_ctor, true, false, true)?;
    def_gc(
        scope,
        cache,
        KEY_FILE_LIST_PROTO,
        file_list_proto,
        false,
        false,
        false,
    )?;

    if let Some(proto) = input_proto {
        def_dom_accessor(
            scope,
            proto,
            "files",
            N_MISC_INPUT_FILES,
            Some(N_MISC_INPUT_FILES_SET),
            function_proto,
        )?;
        def_dom_accessor(
            scope,
            proto,
            "valueAsDate",
            N_MISC_INPUT_VALUE_AS_DATE,
            Some(N_MISC_INPUT_VALUE_AS_DATE_SET),
            function_proto,
        )?;
        def_dom_accessor(
            scope,
            proto,
            "valueAsNumber",
            N_MISC_INPUT_VALUE_AS_NUMBER,
            Some(N_MISC_INPUT_VALUE_AS_NUMBER_SET),
            function_proto,
        )?;
        for (name, id) in [
            ("stepUp", N_MISC_INPUT_STEP_UP),
            ("stepDown", N_MISC_INPUT_STEP_DOWN),
        ] {
            let func = make_fn(scope, name, 0, id, function_proto, false)?;
            def_gc(scope, proto, name, func, true, true, true)?;
        }
    }
    if let Some(proto) = image_proto {
        for (name, id) in [
            ("naturalWidth", N_MISC_IMAGE_NATURAL_WIDTH),
            ("naturalHeight", N_MISC_IMAGE_NATURAL_HEIGHT),
            ("complete", N_MISC_IMAGE_COMPLETE),
        ] {
            def_dom_attribute(scope, proto, name, id, function_proto)?;
        }
        let decode = make_fn(
            scope,
            "decode",
            0,
            N_MISC_IMAGE_DECODE,
            function_proto,
            false,
        )?;
        def_gc(scope, proto, "decode", decode, true, true, true)?;
    }
    if let Some(proto) = video_proto {
        def_dom_attribute(
            scope,
            proto,
            "videoWidth",
            N_MISC_VIDEO_WIDTH,
            function_proto,
        )?;
        def_dom_attribute(
            scope,
            proto,
            "videoHeight",
            N_MISC_VIDEO_HEIGHT,
            function_proto,
        )?;
    }
    if let Some(proto) = legend_proto {
        def_dom_attribute(scope, proto, "form", N_MISC_LEGEND_FORM, function_proto)?;
    }
    if let Some(proto) = script_proto {
        def_dom_accessor(
            scope,
            proto,
            "innerText",
            N_MISC_SCRIPT_INNER_TEXT,
            Some(N_MISC_SCRIPT_INNER_TEXT_SET),
            function_proto,
        )?;
        def_dom_accessor(
            scope,
            proto,
            "text",
            N_MISC_SCRIPT_TEXT,
            Some(N_MISC_SCRIPT_TEXT_SET),
            function_proto,
        )?;
        def_dom_accessor(
            scope,
            proto,
            "textContent",
            N_DOM_TEXT_CONTENT,
            Some(N_DOM_TEXT_CONTENT_SET),
            function_proto,
        )?;
    }
    if let Some(ctor) = script_ctor {
        let supports = make_fn(
            scope,
            "supports",
            1,
            N_MISC_SCRIPT_SUPPORTS,
            function_proto,
            false,
        )?;
        def_gc(scope, ctor, "supports", supports, true, true, true)?;
    }
    Ok(())
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = month + if month > 2 { -3 } else { 9 };
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let mut year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    if month <= 2 {
        year += 1;
    }
    (year, month, day)
}

impl<'gc> Interp<'gc> {
    fn new_empty_file_list(&mut self) -> Result<Val<'gc>, Fail<'gc>> {
        let proto_val = {
            let cache = self.dom_cache_value()?;
            self.get_str(cache, KEY_FILE_LIST_PROTO)?
        };
        let proto = proto_val
            .cell
            .ok_or_else(|| host("FileList.prototype is not installed"))?;
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_ORDINARY);
            cell.proto = token.field(proto);
            cell
        })?;
        let array = self.new_array()?;
        self.def_val(
            cell,
            &PKey::Str("\0fileList.files".to_owned()),
            array,
            true,
            false,
            false,
        )?;
        Ok(Val::from_cell(cell))
    }

    pub(crate) fn new_file_list_with(&mut self, files: &[Val<'gc>]) -> Result<Val<'gc>, Fail<'gc>> {
        let list = self.new_empty_file_list()?;
        self.set_file_list_files(list, files)?;
        Ok(list)
    }

    pub(crate) fn set_file_list_files(
        &mut self,
        list: Val<'gc>,
        files: &[Val<'gc>],
    ) -> Result<(), Fail<'gc>> {
        let array = self.new_array()?;
        for (index, file) in files.iter().enumerate() {
            self.set_str(array, &index.to_string(), *file, false)?;
        }
        self.set_length(
            array,
            f64::from(u32::try_from(files.len()).unwrap_or(u32::MAX)),
        )?;
        if let Some(cell) = list.cell {
            self.def_val(
                cell,
                &PKey::Str("\0fileList.files".to_owned()),
                array,
                true,
                false,
                false,
            )?;
        }
        Ok(())
    }

    fn file_list_array(&mut self, this: Val<'gc>) -> Result<Option<Val<'gc>>, Fail<'gc>> {
        let files = self.get_str(this, "\0fileList.files")?;
        if self.is_undefined(files) {
            Ok(None)
        } else {
            Ok(Some(files))
        }
    }

    fn file_list_brand(&mut self, this: Val<'gc>) -> Result<(), Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        let cache = self.dom_cache_value()?;
        let proto_val = self.get_str(cache, KEY_FILE_LIST_PROTO)?;
        let proto = proto_val
            .cell
            .ok_or_else(|| host("FileList.prototype is not installed"))?;
        let actual = self
            .scope
            .read_field(cell, |cell| &cell.proto)
            .map_err(fail_gc)?;
        if actual != Some(proto) {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(())
    }

    fn file_list_length(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.file_list_brand(this)?;
        let Some(array) = self.file_list_array(this)? else {
            return Ok(Val::number(0.0));
        };
        let length = self.length_of(array)?;
        Ok(Val::number(length.max(0.0)))
    }

    fn file_list_item(&mut self, this: Val<'gc>, index: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.file_list_brand(this)?;
        let index = self.dom_unsigned_long(index)?;
        let Some(array) = self.file_list_array(this)? else {
            return Ok(Val::null());
        };
        let length = self.length_of(array)?;
        if f64::from(index) >= length {
            return Ok(Val::null());
        }
        self.get_index(array, index)
    }

    fn html_local_checked(&mut self, this: Val<'gc>, local: &str) -> Result<u64, Fail<'gc>> {
        let handle = self.dom_element_handle(this)?;
        let namespace = self.dom_host_call(|host| host.namespace_uri(handle))?;
        let actual = self.dom_host_call(|host| host.local_name(handle))?;
        if namespace.as_deref() != Some(HTML_NAMESPACE_URI) || actual != local {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(handle)
    }

    fn input_type_of(&mut self, handle: u64) -> Result<String, Fail<'gc>> {
        let kind = self
            .dom_host_call(|host| host.get_attribute(handle, "type"))?
            .unwrap_or_default()
            .to_ascii_lowercase();
        Ok(if kind.is_empty() {
            "text".to_owned()
        } else {
            kind
        })
    }

    fn input_files(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.html_local_checked(this, "input")?;
        if self.input_type_of(handle)? != "file" {
            return Ok(Val::null());
        }
        let existing = self.get_str(this, "\0input.files")?;
        if !self.is_undefined(existing) && !self.is_null(existing) {
            return Ok(existing);
        }
        let files = self.new_empty_file_list()?;
        if let Some(cell) = this.cell {
            self.def_val(
                cell,
                &PKey::Str("\0input.files".to_owned()),
                files,
                true,
                false,
                true,
            )?;
        }
        Ok(files)
    }

    fn input_set_files(&mut self, this: Val<'gc>, value: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.html_local_checked(this, "input")?;
        if self.input_type_of(handle)? != "file" {
            return Err(
                self.dom_exception("InvalidStateError", "files is only settable on file inputs")
            );
        }
        if self.is_null(value) || self.is_undefined(value) {
            if let Some(cell) = this.cell {
                self.def_val(
                    cell,
                    &PKey::Str("\0input.files".to_owned()),
                    Val::null(),
                    true,
                    false,
                    true,
                )?;
            }
            return Ok(Val::undef());
        }
        self.file_list_brand(value)?;
        if let Some(cell) = this.cell {
            self.def_val(
                cell,
                &PKey::Str("\0input.files".to_owned()),
                value,
                true,
                false,
                true,
            )?;
        }
        Ok(Val::undef())
    }

    fn input_value_as_date(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.html_local_checked(this, "input")?;
        if self.input_type_of(handle)? != "date" {
            return Ok(Val::null());
        }
        let value = self.dom_host_call(|host| host.control_value(handle))?;
        let mut parts = value.split('-');
        let (Some(year), Some(month), Some(day), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Ok(Val::null());
        };
        let (Ok(year), Ok(month), Ok(day)) = (
            year.parse::<i64>(),
            month.parse::<i64>(),
            day.parse::<i64>(),
        ) else {
            return Ok(Val::null());
        };
        if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
            return Ok(Val::null());
        }
        let ms = (days_from_civil(year, month, day) as f64) * 86_400_000.0;
        let global = Val::from_cell(self.global);
        let date_ctor = self.get_str(global, "Date")?;
        self.construct(date_ctor, vec![Val::number(ms)])
    }

    fn input_set_value_as_date(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.html_local_checked(this, "input")?;
        if self.input_type_of(handle)? != "date" {
            return Err(self.dom_exception(
                "InvalidStateError",
                "valueAsDate is only supported for date inputs",
            ));
        }
        let text = if self.is_null(value) {
            String::new()
        } else {
            let number = self.to_number(value)?;
            if !number.is_finite() {
                return Err(self.type_error("valueAsDate must be a valid Date"));
            }
            #[allow(clippy::cast_possible_truncation)]
            let days = (number / 86_400_000.0).floor() as i64;
            let (year, month, day) = civil_from_days(days);
            format!("{year:04}-{month:02}-{day:02}")
        };
        self.dom_host_call(|host| host.set_control_value(handle, &text))?;
        Ok(Val::undef())
    }

    fn input_value_as_number(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.html_local_checked(this, "input")?;
        if !matches!(self.input_type_of(handle)?.as_str(), "number" | "range") {
            return Ok(Val::number(f64::NAN));
        }
        let value = self.dom_host_call(|host| host.control_value(handle))?;
        let trimmed = value.trim();
        let number = if trimmed.is_empty() {
            0.0
        } else {
            trimmed
                .parse::<f64>()
                .ok()
                .filter(|number| number.is_finite())
                .unwrap_or(f64::NAN)
        };
        Ok(Val::number(number))
    }

    fn input_set_value_as_number(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.html_local_checked(this, "input")?;
        if !matches!(self.input_type_of(handle)?.as_str(), "number" | "range") {
            return Err(self.dom_exception(
                "InvalidStateError",
                "valueAsNumber is only supported for numeric inputs",
            ));
        }
        let number = self.to_number(value)?;
        let text = if number.is_nan() {
            String::new()
        } else if !number.is_finite() {
            return Err(self.type_error("valueAsNumber must be finite or NaN"));
        } else if number == 0.0 {
            "0".to_owned()
        } else {
            format!("{number}")
        };
        self.dom_host_call(|host| host.set_control_value(handle, &text))?;
        Ok(Val::undef())
    }

    fn input_step(
        &mut self,
        this: Val<'gc>,
        count: Val<'gc>,
        arg_count: usize,
        up: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.html_local_checked(this, "input")?;
        if !matches!(self.input_type_of(handle)?.as_str(), "number" | "range") {
            return Err(self.dom_exception(
                "InvalidStateError",
                "stepUp/stepDown require a numeric input",
            ));
        }
        let delta = if arg_count == 0 || self.is_undefined(count) {
            1_i64
        } else {
            let number = self.to_integer(count)?;
            if !number.is_finite() || number.abs() > 9_007_199_254_740_991.0 {
                return Err(self.type_error("step count is out of range"));
            }
            #[allow(clippy::cast_possible_truncation)]
            let delta = number as i64;
            if delta == 0 {
                return Ok(Val::undef());
            }
            delta
        };
        let step = self
            .dom_host_call(|host| host.get_attribute(handle, "step"))?
            .and_then(|text| text.trim().parse::<f64>().ok())
            .filter(|value| value.is_finite() && *value > 0.0)
            .unwrap_or(1.0);
        let min = self
            .dom_host_call(|host| host.get_attribute(handle, "min"))?
            .and_then(|text| text.trim().parse::<f64>().ok())
            .filter(|value| value.is_finite());
        let max = self
            .dom_host_call(|host| host.get_attribute(handle, "max"))?
            .and_then(|text| text.trim().parse::<f64>().ok())
            .filter(|value| value.is_finite());
        let value_text = self.dom_host_call(|host| host.control_value(handle))?;
        let base = value_text
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|value| value.is_finite())
            .or(min)
            .unwrap_or(0.0);
        let signed = if up { delta } else { -delta };
        #[allow(clippy::cast_precision_loss)]
        let mut result = base + (signed as f64) * step;
        if let Some(min) = min {
            result = result.max(min);
        }
        if let Some(max) = max {
            result = result.min(max);
        }
        let text = if result == 0.0 {
            "0".to_owned()
        } else {
            format!("{result}")
        };
        self.dom_host_call(|host| host.set_control_value(handle, &text))?;
        Ok(Val::undef())
    }

    fn image_complete(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.html_local_checked(this, "img")?;
        let src = self
            .dom_host_call(|host| host.get_attribute(handle, "src"))?
            .unwrap_or_default();
        let srcset = self
            .dom_host_call(|host| host.get_attribute(handle, "srcset"))?
            .unwrap_or_default();
        Ok(Val::bool(src.is_empty() && srcset.is_empty()))
    }

    fn image_decode(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.html_local_checked(this, "img")?;
        let promise = self.new_async_promise()?;
        let src = self
            .dom_host_call(|host| host.get_attribute(handle, "src"))?
            .unwrap_or_default();
        if src.is_empty() {
            self.async_resolve_result(promise, Val::undef())?;
        } else {
            let error = self.dom_exception_value(
                "EncodingError",
                "the image could not be decoded by this embedder",
            )?;
            self.async_reject_result(promise, error)?;
        }
        Ok(Val::from_cell(promise))
    }

    fn legend_form(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.html_local_checked(this, "legend")?;
        let mut cursor = self.dom_host_call(|host| host.parent(handle))?;
        while let Some(node) = cursor {
            if self.dom_host_call(|host| host.node_type(node))? == 1 {
                let namespace = self.dom_host_call(|host| host.namespace_uri(node))?;
                let local = self.dom_host_call(|host| host.local_name(node))?;
                if namespace.as_deref() == Some(HTML_NAMESPACE_URI) && local == "form" {
                    return self.dom_wrap(node);
                }
            }
            cursor = self.dom_host_call(|host| host.parent(node))?;
        }
        Ok(Val::null())
    }

    fn script_text(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.html_local_checked(this, "script")?;
        let text = self.dom_host_call(|host| host.text_content(handle))?;
        self.new_string(&text)
    }

    fn script_set_text(&mut self, this: Val<'gc>, value: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let _ = self.html_local_checked(this, "script")?;
        let text = if self.is_null(value) {
            String::new()
        } else {
            self.to_string(value)?
        };
        let text_val = self.new_string(&text)?;
        self.dom_set_text_content(this, text_val)
    }

    fn script_supports(
        &mut self,
        value: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        let kind = self.to_string(value)?;
        Ok(Val::bool(matches!(
            kind.to_ascii_lowercase().as_str(),
            "classic" | "module" | "importmap" | "speculationrules"
        )))
    }
}
