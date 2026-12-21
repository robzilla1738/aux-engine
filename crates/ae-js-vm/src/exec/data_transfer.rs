//! `DataTransfer`, `DataTransferItemList`, `DataTransferItem`, and
//! `DragEvent.dataTransfer`.
//!
//! Spec: WHATWG HTML §6.11 (`DataTransfer`, `DataTransferItemList`,
//! `DataTransferItem`, drag data store) and §6.11.5 (`DragEvent.dataTransfer`).

use ae_gc::{Gc, GcError, GcScope};

use super::{CallMode, Fail, Interp, PKey, Val, host};
use crate::cell::{JsCell, KIND_ORDINARY};
use crate::native::{
    Method, apply_new_target, def_brand, def_constructible_interface, def_dom_accessor,
    def_dom_attribute, def_gc, def_interface, install_enumerable, ordinary, set_proto,
};

const KEY_DT_PROTO: &str = "dt.proto";
const KEY_DT_LIST_PROTO: &str = "dt.list.proto";
const KEY_DT_ITEM_PROTO: &str = "dt.item.proto";

pub(crate) const N_DT_CTOR: u32 = 6300;
pub(crate) const N_DT_DROP_EFFECT: u32 = 6301;
pub(crate) const N_DT_DROP_EFFECT_SET: u32 = 6302;
pub(crate) const N_DT_EFFECT_ALLOWED: u32 = 6303;
pub(crate) const N_DT_EFFECT_ALLOWED_SET: u32 = 6304;
pub(crate) const N_DT_ITEMS: u32 = 6305;
pub(crate) const N_DT_SET_DRAG_IMAGE: u32 = 6306;
pub(crate) const N_DT_TYPES: u32 = 6307;
pub(crate) const N_DT_GET_DATA: u32 = 6308;
pub(crate) const N_DT_SET_DATA: u32 = 6309;
pub(crate) const N_DT_CLEAR_DATA: u32 = 6310;
pub(crate) const N_DT_FILES: u32 = 6311;
pub(crate) const N_DT_LIST_LENGTH: u32 = 6312;
pub(crate) const N_DT_LIST_ADD: u32 = 6313;
pub(crate) const N_DT_LIST_REMOVE: u32 = 6314;
pub(crate) const N_DT_LIST_CLEAR: u32 = 6315;
pub(crate) const N_DT_ITEM_KIND: u32 = 6316;
pub(crate) const N_DT_ITEM_TYPE: u32 = 6317;
pub(crate) const N_DT_ITEM_GET_AS_STRING: u32 = 6318;
pub(crate) const N_DT_ITEM_GET_AS_FILE: u32 = 6319;
pub(crate) const N_DT_DRAG_EVENT_DATA_TRANSFER: u32 = 6320;

/// Whether `id` belongs to this data-transfer module.
pub(crate) fn owns(id: u32) -> bool {
    (N_DT_CTOR..=N_DT_DRAG_EVENT_DATA_TRANSFER).contains(&id)
}

/// Dispatches data-transfer natives.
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
        N_DT_CTOR => vm.dt_constructor(new_target, construct),
        N_DT_DROP_EFFECT => vm.dt_string_prop(this, "\0dt.dropEffect"),
        N_DT_DROP_EFFECT_SET => vm.dt_set_enum(
            this,
            "\0dt.dropEffect",
            arg(0),
            &["none", "copy", "link", "move"],
        ),
        N_DT_EFFECT_ALLOWED => vm.dt_string_prop(this, "\0dt.effectAllowed"),
        N_DT_EFFECT_ALLOWED_SET => vm.dt_set_enum(
            this,
            "\0dt.effectAllowed",
            arg(0),
            &[
                "uninitialized",
                "none",
                "copy",
                "copyLink",
                "copyMove",
                "link",
                "linkMove",
                "move",
                "all",
            ],
        ),
        N_DT_ITEMS => {
            vm.dt_require(this)?;
            vm.get_str(this, "\0dt.items")
        }
        N_DT_SET_DRAG_IMAGE => vm.dt_set_drag_image(this, args),
        N_DT_TYPES => vm.dt_types(this),
        N_DT_GET_DATA => vm.dt_get_data(this, arg(0)),
        N_DT_SET_DATA => vm.dt_set_data(this, args),
        N_DT_CLEAR_DATA => vm.dt_clear_data(this, args),
        N_DT_FILES => vm.dt_files(this),
        N_DT_LIST_LENGTH => vm.dt_list_length(this),
        N_DT_LIST_ADD => vm.dt_list_add(this, args),
        N_DT_LIST_REMOVE => vm.dt_list_remove(this, arg(0)),
        N_DT_LIST_CLEAR => vm.dt_list_clear(this),
        N_DT_ITEM_KIND => vm.dt_item_string(this, "\0dtItem.kind"),
        N_DT_ITEM_TYPE => vm.dt_item_string(this, "\0dtItem.type"),
        N_DT_ITEM_GET_AS_STRING => vm.dt_item_get_as_string(this, arg(0)),
        N_DT_ITEM_GET_AS_FILE => vm.dt_item_get_as_file(this),
        N_DT_DRAG_EVENT_DATA_TRANSFER => vm.drag_event_data_transfer(this),
        _ => Err(host("unknown data transfer native id")),
    }
}

/// Requires `value` to be a branded `DataTransfer`.
pub(crate) fn require_data_transfer<'gc>(
    vm: &mut Interp<'gc>,
    value: Val<'gc>,
) -> Result<(), Fail<'gc>> {
    vm.dt_require(value).map(|_| ())
}

/// Installs the data-transfer interfaces and `DragEvent.dataTransfer`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn install<'gc>(
    scope: &mut GcScope<'gc>,
    global: Gc<'gc, JsCell>,
    cache: Gc<'gc, JsCell>,
    object_proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
    drag_event_proto: Option<Gc<'gc, JsCell>>,
) -> Result<(), GcError> {
    let item_proto = ordinary(scope)?;
    set_proto(scope, item_proto, object_proto)?;
    def_brand(scope, item_proto, string_proto, "DataTransferItem")?;
    for (name, id) in [("kind", N_DT_ITEM_KIND), ("type", N_DT_ITEM_TYPE)] {
        def_dom_attribute(scope, item_proto, name, id, function_proto)?;
    }
    install_enumerable(
        scope,
        item_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "getAsString",
                id: N_DT_ITEM_GET_AS_STRING,
                length: 1,
            },
            Method {
                name: "getAsFile",
                id: N_DT_ITEM_GET_AS_FILE,
                length: 0,
            },
        ],
    )?;
    let item_ctor = def_interface(scope, "DataTransferItem", item_proto, function_proto, None)?;
    def_gc(
        scope,
        global,
        "DataTransferItem",
        item_ctor,
        true,
        false,
        true,
    )?;
    def_gc(
        scope,
        cache,
        KEY_DT_ITEM_PROTO,
        item_proto,
        false,
        false,
        false,
    )?;

    let list_proto = ordinary(scope)?;
    set_proto(scope, list_proto, object_proto)?;
    def_brand(scope, list_proto, string_proto, "DataTransferItemList")?;
    def_dom_attribute(
        scope,
        list_proto,
        "length",
        N_DT_LIST_LENGTH,
        function_proto,
    )?;
    install_enumerable(
        scope,
        list_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "add",
                id: N_DT_LIST_ADD,
                length: 1,
            },
            Method {
                name: "remove",
                id: N_DT_LIST_REMOVE,
                length: 1,
            },
            Method {
                name: "clear",
                id: N_DT_LIST_CLEAR,
                length: 0,
            },
        ],
    )?;
    let list_ctor = def_interface(
        scope,
        "DataTransferItemList",
        list_proto,
        function_proto,
        None,
    )?;
    def_gc(
        scope,
        global,
        "DataTransferItemList",
        list_ctor,
        true,
        false,
        true,
    )?;
    def_gc(
        scope,
        cache,
        KEY_DT_LIST_PROTO,
        list_proto,
        false,
        false,
        false,
    )?;

    let dt_proto = ordinary(scope)?;
    set_proto(scope, dt_proto, object_proto)?;
    def_brand(scope, dt_proto, string_proto, "DataTransfer")?;
    for (name, getter, setter) in [
        ("dropEffect", N_DT_DROP_EFFECT, Some(N_DT_DROP_EFFECT_SET)),
        (
            "effectAllowed",
            N_DT_EFFECT_ALLOWED,
            Some(N_DT_EFFECT_ALLOWED_SET),
        ),
    ] {
        def_dom_accessor(scope, dt_proto, name, getter, setter, function_proto)?;
    }
    for (name, id) in [
        ("items", N_DT_ITEMS),
        ("types", N_DT_TYPES),
        ("files", N_DT_FILES),
    ] {
        def_dom_attribute(scope, dt_proto, name, id, function_proto)?;
    }
    install_enumerable(
        scope,
        dt_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "setDragImage",
                id: N_DT_SET_DRAG_IMAGE,
                length: 3,
            },
            Method {
                name: "getData",
                id: N_DT_GET_DATA,
                length: 1,
            },
            Method {
                name: "setData",
                id: N_DT_SET_DATA,
                length: 2,
            },
            Method {
                name: "clearData",
                id: N_DT_CLEAR_DATA,
                length: 0,
            },
        ],
    )?;
    let dt_ctor = def_constructible_interface(
        scope,
        "DataTransfer",
        0,
        N_DT_CTOR,
        dt_proto,
        function_proto,
        None,
    )?;
    def_gc(scope, global, "DataTransfer", dt_ctor, true, false, true)?;
    def_gc(scope, cache, KEY_DT_PROTO, dt_proto, false, false, false)?;

    if let Some(proto) = drag_event_proto {
        def_dom_attribute(
            scope,
            proto,
            "dataTransfer",
            N_DT_DRAG_EVENT_DATA_TRANSFER,
            function_proto,
        )?;
    }
    Ok(())
}

fn normalize_format(format: &str) -> String {
    let lower = format.to_ascii_lowercase();
    match lower.as_str() {
        "text" => "text/plain".to_owned(),
        "url" => "text/uri-list".to_owned(),
        _ => lower,
    }
}

impl<'gc> Interp<'gc> {
    fn dt_proto_cached(&mut self, key: &str) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let cache = self.dom_cache_value()?;
        let proto = self.get_str(cache, key)?;
        proto
            .cell
            .ok_or_else(|| host("DataTransfer prototype is not installed"))
    }

    fn dt_branded(
        &mut self,
        this: Val<'gc>,
        brand_key: &str,
    ) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.kind(cell)? != KIND_ORDINARY {
            return Err(self.type_error("Illegal invocation"));
        }
        let brand = self.get_str(this, brand_key)?;
        if self.is_undefined(brand) || !self.to_boolean(brand)? {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(cell)
    }

    fn dt_require(&mut self, this: Val<'gc>) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        self.dt_branded(this, "\0dt.brand")
    }

    fn dt_list_require(&mut self, this: Val<'gc>) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        self.dt_branded(this, "\0dtList.brand")
    }

    fn dt_item_require(&mut self, this: Val<'gc>) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        self.dt_branded(this, "\0dtItem.brand")
    }

    fn new_dt_item(
        &mut self,
        kind: &str,
        type_name: &str,
        data: Val<'gc>,
        file: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let proto = self.dt_proto_cached(KEY_DT_ITEM_PROTO)?;
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_ORDINARY);
            cell.proto = token.field(proto);
            cell
        })?;
        let kind_val = self.new_string(kind)?;
        let type_val = self.new_string(type_name)?;
        for (key, value) in [
            ("\0dtItem.brand", Val::bool(true)),
            ("\0dtItem.kind", kind_val),
            ("\0dtItem.type", type_val),
            ("\0dtItem.data", data),
            ("\0dtItem.file", file),
        ] {
            self.def_val(cell, &PKey::Str(key.to_owned()), value, true, false, false)?;
        }
        Ok(Val::from_cell(cell))
    }

    fn dt_ctor_items(&mut self, dt: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let list = self.get_str(dt, "\0dt.items")?;
        self.get_str(list, "\0dtList.items")
    }

    fn dt_set_list_array(&mut self, list: Val<'gc>, array: Val<'gc>) -> Result<(), Fail<'gc>> {
        let Some(cell) = list.cell else {
            return Err(host("DataTransferItemList is not an object"));
        };
        self.def_val(
            cell,
            &PKey::Str("\0dtList.items".to_owned()),
            array,
            true,
            false,
            false,
        )?;
        self.dt_sync_list_indices(list, array)
    }

    fn dt_sync_list_indices(&mut self, list: Val<'gc>, array: Val<'gc>) -> Result<(), Fail<'gc>> {
        let Some(cell) = list.cell else {
            return Err(host("DataTransferItemList is not an object"));
        };
        self.scope
            .mutate_cell(cell, |cell, _| {
                cell.props.retain(|prop| {
                    !matches!(&prop.key, crate::cell::Key::Str(name) if name.parse::<u32>().is_ok())
                });
            })
            .map_err(|_| host("GC failure"))?;
        let length = self.length_of(array)?;
        let count = u32::try_from(length.max(0.0) as u64).unwrap_or(0);
        for index in 0..count {
            let item = self.get_index(array, index)?;
            self.def_val(cell, &PKey::Index(index), item, false, true, true)?;
        }
        Ok(())
    }

    fn dt_constructor(
        &mut self,
        new_target: Val<'gc>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !construct {
            return Err(self.type_error("Constructor DataTransfer requires 'new'"));
        }
        let proto = self.dt_proto_cached(KEY_DT_PROTO)?;
        let list_proto = self.dt_proto_cached(KEY_DT_LIST_PROTO)?;
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_ORDINARY);
            cell.proto = token.field(proto);
            cell
        })?;
        let drop_effect = self.new_string("none")?;
        let effect_allowed = self.new_string("uninitialized")?;
        self.def_val(
            cell,
            &PKey::Str("\0dt.brand".to_owned()),
            Val::bool(true),
            true,
            false,
            false,
        )?;
        self.def_val(
            cell,
            &PKey::Str("\0dt.dropEffect".to_owned()),
            drop_effect,
            true,
            false,
            false,
        )?;
        self.def_val(
            cell,
            &PKey::Str("\0dt.effectAllowed".to_owned()),
            effect_allowed,
            true,
            false,
            false,
        )?;
        let list_cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_ORDINARY);
            cell.proto = token.field(list_proto);
            cell
        })?;
        let items = self.new_array()?;
        self.def_val(
            list_cell,
            &PKey::Str("\0dtList.brand".to_owned()),
            Val::bool(true),
            true,
            false,
            false,
        )?;
        self.def_val(
            list_cell,
            &PKey::Str("\0dtList.items".to_owned()),
            items,
            true,
            false,
            false,
        )?;
        self.def_val(
            cell,
            &PKey::Str("\0dt.items".to_owned()),
            Val::from_cell(list_cell),
            true,
            false,
            false,
        )?;
        apply_new_target(self, Val::from_cell(cell), new_target)
    }

    fn dt_string_prop(&mut self, this: Val<'gc>, key: &str) -> Result<Val<'gc>, Fail<'gc>> {
        self.dt_require(this)?;
        self.get_str(this, key)
    }

    fn dt_set_enum(
        &mut self,
        this: Val<'gc>,
        key: &str,
        value: Val<'gc>,
        allowed: &[&str],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.dt_require(this)?;
        let text = self.to_string(value)?;
        if allowed.contains(&text.as_str()) {
            let stored = self.new_string(&text)?;
            self.def_val(cell, &PKey::Str(key.to_owned()), stored, true, false, false)?;
        }
        Ok(Val::undef())
    }

    fn dt_set_drag_image(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.dt_require(this)?;
        let image = self.dom_element_handle(args[0])?;
        let _ = self.to_integer(args[1])?;
        let _ = self.to_integer(args[2])?;
        let x = self.to_integer(args[1])?;
        let y = self.to_integer(args[2])?;
        let image_val = self.dom_wrap(image)?;
        self.def_val(
            cell,
            &PKey::Str("\0dt.dragImage".to_owned()),
            image_val,
            true,
            false,
            false,
        )?;
        self.def_val(
            cell,
            &PKey::Str("\0dt.dragX".to_owned()),
            Val::number(x),
            true,
            false,
            false,
        )?;
        self.def_val(
            cell,
            &PKey::Str("\0dt.dragY".to_owned()),
            Val::number(y),
            true,
            false,
            false,
        )?;
        Ok(Val::undef())
    }

    fn dt_types(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dt_require(this)?;
        let items = self.dt_ctor_items(this)?;
        let length = self.length_of(items)?;
        let count = u32::try_from(length.max(0.0) as u64).unwrap_or(0);
        let mut seen = Vec::new();
        for index in 0..count {
            let item = self.get_index(items, index)?;
            let type_val = self.get_str(item, "\0dtItem.type")?;
            let text = self.to_string(type_val)?;
            if !seen.contains(&text) {
                seen.push(text);
            }
        }
        let array = self.new_array()?;
        for (index, text) in seen.iter().enumerate() {
            let value = self.new_string(text)?;
            self.set_str(array, &index.to_string(), value, false)?;
        }
        let length = u32::try_from(seen.len()).unwrap_or(u32::MAX);
        self.set_length(array, f64::from(length))?;
        let global = Val::from_cell(self.global);
        let object_ctor = self.get_str(global, "Object")?;
        let freeze = self.get_str(object_ctor, "freeze")?;
        if self.is_callable(freeze)? {
            let _ = self.call_value(freeze, object_ctor, &[array], CallMode::Call)?;
        }
        Ok(array)
    }

    fn dt_get_data(&mut self, this: Val<'gc>, format: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dt_require(this)?;
        let target = normalize_format(&self.to_string(format)?);
        let items = self.dt_ctor_items(this)?;
        let length = self.length_of(items)?;
        let count = u32::try_from(length.max(0.0) as u64).unwrap_or(0);
        for index in 0..count {
            let item = self.get_index(items, index)?;
            let kind_val = self.get_str(item, "\0dtItem.kind")?;
            let kind = self.to_string(kind_val)?;
            let type_val = self.get_str(item, "\0dtItem.type")?;
            let type_name = self.to_string(type_val)?;
            if kind == "string" && type_name == target {
                return self.get_str(item, "\0dtItem.data");
            }
        }
        self.new_string("")
    }

    fn dt_set_data(&mut self, this: Val<'gc>, args: &[Val<'gc>]) -> Result<Val<'gc>, Fail<'gc>> {
        self.dt_require(this)?;
        let target = normalize_format(&self.to_string(args[0])?);
        let data = self.to_string(args[1])?;
        let items = self.dt_ctor_items(this)?;
        let length = self.length_of(items)?;
        let count = u32::try_from(length.max(0.0) as u64).unwrap_or(0);
        if let Some(index) = self.find_string_item(items, count, &target)? {
            let item = self.get_index(items, index)?;
            let item_cell = item
                .cell
                .ok_or_else(|| host("DataTransferItem is not an object"))?;
            let data_val = self.new_string(&data)?;
            self.def_val(
                item_cell,
                &PKey::Str("\0dtItem.data".to_owned()),
                data_val,
                true,
                false,
                false,
            )?;
            return Ok(Val::undef());
        }
        let null = Val::null();
        let item = self.new_dt_item("string", &target, null, null)?;
        let item_cell = item
            .cell
            .ok_or_else(|| host("DataTransferItem is not an object"))?;
        let data_val = self.new_string(&data)?;
        self.def_val(
            item_cell,
            &PKey::Str("\0dtItem.data".to_owned()),
            data_val,
            true,
            false,
            false,
        )?;
        self.set_str(items, &count.to_string(), item, true)?;
        self.set_length(items, f64::from(count.saturating_add(1)))?;
        let list = self.get_str(this, "\0dt.items")?;
        self.dt_sync_list_indices(list, items)?;
        Ok(Val::undef())
    }

    fn find_string_item(
        &mut self,
        items: Val<'gc>,
        count: u32,
        target: &str,
    ) -> Result<Option<u32>, Fail<'gc>> {
        for index in 0..count {
            let item = self.get_index(items, index)?;
            let kind_val = self.get_str(item, "\0dtItem.kind")?;
            let kind = self.to_string(kind_val)?;
            let type_val = self.get_str(item, "\0dtItem.type")?;
            let type_name = self.to_string(type_val)?;
            if kind == "string" && type_name == target {
                return Ok(Some(index));
            }
        }
        Ok(None)
    }

    fn dt_clear_data(&mut self, this: Val<'gc>, args: &[Val<'gc>]) -> Result<Val<'gc>, Fail<'gc>> {
        self.dt_require(this)?;
        let target = match args.first().copied() {
            Some(value) if !self.is_undefined(value) => {
                Some(normalize_format(&self.to_string(value)?))
            }
            _ => None,
        };
        let items = self.dt_ctor_items(this)?;
        let length = self.length_of(items)?;
        let count = u32::try_from(length.max(0.0) as u64).unwrap_or(0);
        let new_items = self.new_array()?;
        let mut kept = 0u32;
        for index in 0..count {
            let item = self.get_index(items, index)?;
            let kind_val = self.get_str(item, "\0dtItem.kind")?;
            let kind = self.to_string(kind_val)?;
            let type_val = self.get_str(item, "\0dtItem.type")?;
            let type_name = self.to_string(type_val)?;
            let remove =
                kind == "string" && target.as_deref().is_none_or(|wanted| type_name == wanted);
            if !remove {
                self.set_str(new_items, &kept.to_string(), item, true)?;
                kept += 1;
            }
        }
        self.set_length(new_items, f64::from(kept))?;
        let list = self.get_str(this, "\0dt.items")?;
        self.dt_set_list_array(list, new_items)?;
        Ok(Val::undef())
    }

    fn dt_files(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dt_require(this)?;
        let items = self.dt_ctor_items(this)?;
        let length = self.length_of(items)?;
        let count = u32::try_from(length.max(0.0) as u64).unwrap_or(0);
        let mut files = Vec::new();
        for index in 0..count {
            let item = self.get_index(items, index)?;
            let kind_val = self.get_str(item, "\0dtItem.kind")?;
            let kind = self.to_string(kind_val)?;
            if kind == "file" {
                let file = self.get_str(item, "\0dtItem.file")?;
                if !self.is_undefined(file) && !self.is_null(file) {
                    files.push(file);
                }
            }
        }
        let existing = self.get_str(this, "\0dt.files")?;
        if !self.is_undefined(existing) && !self.is_null(existing) {
            self.set_file_list_files(existing, &files)?;
            return Ok(existing);
        }
        let list = self.new_file_list_with(&files)?;
        if let Some(cell) = this.cell {
            self.def_val(
                cell,
                &PKey::Str("\0dt.files".to_owned()),
                list,
                true,
                false,
                false,
            )?;
        }
        Ok(list)
    }

    fn dt_list_length(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dt_list_require(this)?;
        let items = self.get_str(this, "\0dtList.items")?;
        let length = self.length_of(items)?;
        Ok(Val::number(length.max(0.0)))
    }

    fn dt_list_add(&mut self, this: Val<'gc>, args: &[Val<'gc>]) -> Result<Val<'gc>, Fail<'gc>> {
        self.dt_list_require(this)?;
        let items = self.get_str(this, "\0dtList.items")?;
        let length = self.length_of(items)?;
        let count = u32::try_from(length.max(0.0) as u64).unwrap_or(0);
        if args.len() >= 2 {
            let data = self.to_string(args[0])?;
            let target = normalize_format(&self.to_string(args[1])?);
            if let Some(index) = self.find_string_item(items, count, &target)? {
                let item = self.get_index(items, index)?;
                let item_cell = item
                    .cell
                    .ok_or_else(|| host("DataTransferItem is not an object"))?;
                let data_val = self.new_string(&data)?;
                self.def_val(
                    item_cell,
                    &PKey::Str("\0dtItem.data".to_owned()),
                    data_val,
                    true,
                    false,
                    false,
                )?;
                return Ok(item);
            }
            let null = Val::null();
            let item = self.new_dt_item("string", &target, null, null)?;
            let item_cell = item
                .cell
                .ok_or_else(|| host("DataTransferItem is not an object"))?;
            let data_val = self.new_string(&data)?;
            self.def_val(
                item_cell,
                &PKey::Str("\0dtItem.data".to_owned()),
                data_val,
                true,
                false,
                false,
            )?;
            self.set_str(items, &count.to_string(), item, true)?;
            self.set_length(items, f64::from(count.saturating_add(1)))?;
            self.dt_sync_list_indices(this, items)?;
            return Ok(item);
        }
        let file = args[0];
        if !self.is_object(file)? {
            return Err(self.type_error("DataTransferItemList.add expects a File"));
        }
        let type_val = self.get_str(file, "type")?;
        let type_name = if self.is_undefined(type_val) {
            String::new()
        } else {
            self.to_string(type_val)?
        };
        let item = self.new_dt_item("file", &type_name, Val::null(), file)?;
        self.set_str(items, &count.to_string(), item, true)?;
        self.set_length(items, f64::from(count.saturating_add(1)))?;
        self.dt_sync_list_indices(this, items)?;
        Ok(item)
    }

    fn dt_list_remove(&mut self, this: Val<'gc>, index: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dt_list_require(this)?;
        let index = self.dom_unsigned_long(index)?;
        let items = self.get_str(this, "\0dtList.items")?;
        let length = self.length_of(items)?;
        let count = u32::try_from(length.max(0.0) as u64).unwrap_or(0);
        if index >= count {
            return Err(self.dom_exception("IndexSizeError", "index is out of range"));
        }
        let new_items = self.new_array()?;
        let mut kept = 0u32;
        for old_index in 0..count {
            if old_index == index {
                continue;
            }
            let item = self.get_index(items, old_index)?;
            self.set_str(new_items, &kept.to_string(), item, true)?;
            kept += 1;
        }
        self.set_length(new_items, f64::from(kept))?;
        self.dt_set_list_array(this, new_items)?;
        Ok(Val::undef())
    }

    fn dt_list_clear(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dt_list_require(this)?;
        let empty = self.new_array()?;
        self.dt_set_list_array(this, empty)?;
        Ok(Val::undef())
    }

    fn dt_item_string(&mut self, this: Val<'gc>, key: &str) -> Result<Val<'gc>, Fail<'gc>> {
        self.dt_item_require(this)?;
        self.get_str(this, key)
    }

    fn dt_item_get_as_string(
        &mut self,
        this: Val<'gc>,
        callback: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.dt_item_require(this)?;
        if self.is_callable(callback)? {
            let kind_val = self.get_str(this, "\0dtItem.kind")?;
            if self.to_string(kind_val)? == "string" {
                let data = self.get_str(this, "\0dtItem.data")?;
                self.queue_event_loop_task(callback, &[data])?;
            }
        } else if !self.is_null(callback) && !self.is_undefined(callback) {
            return Err(self.type_error("callback is not a function or null"));
        }
        Ok(Val::undef())
    }

    fn dt_item_get_as_file(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dt_item_require(this)?;
        let kind_val = self.get_str(this, "\0dtItem.kind")?;
        if self.to_string(kind_val)? != "file" {
            return Ok(Val::null());
        }
        let file = self.get_str(this, "\0dtItem.file")?;
        if self.is_undefined(file) {
            Ok(Val::null())
        } else {
            Ok(file)
        }
    }

    fn drag_event_data_transfer(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let brand = self.dom_ui_load(this, "\0dragEvent.brand")?;
        if brand.bits != crate::value::bool_bits(true) {
            return Err(self.type_error("Illegal invocation"));
        }
        let value = self.dom_ui_load(this, "\0dragEvent.dataTransfer")?;
        if self.is_undefined(value) {
            Ok(Val::null())
        } else {
            Ok(value)
        }
    }
}

/// Makes the `dataTransfer` dictionary member available to `DragEvent`'s
/// constructor (called from [`super::dom_event`]).
pub(crate) fn drag_event_init<'gc>(
    vm: &mut Interp<'gc>,
    cell: Gc<'gc, JsCell>,
    init: Val<'gc>,
    has_dictionary: bool,
) -> Result<(), Fail<'gc>> {
    let value = if has_dictionary {
        let raw = vm.get_str(init, "dataTransfer")?;
        if vm.is_undefined(raw) || vm.is_null(raw) {
            Val::null()
        } else {
            require_data_transfer(vm, raw)?;
            raw
        }
    } else {
        Val::null()
    };
    vm.dom_ui_store(cell, "\0dragEvent.brand", Val::bool(true))?;
    vm.dom_ui_store(cell, "\0dragEvent.dataTransfer", value)?;
    Ok(())
}
