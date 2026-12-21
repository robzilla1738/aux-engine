//! HTML table interface members: `HTMLTableElement`, `HTMLTableSectionElement`,
//! `HTMLTableRowElement`, and `HTMLTableCellElement`.
//!
//! Spec: WHATWG HTML §4.9.1 (`HTMLTableElement`), §4.9.5–§4.9.7
//! (`HTMLTableSectionElement` for `tbody`/`thead`/`tfoot`), §4.9.8
//! (`HTMLTableRowElement`), and §4.9.9 (`HTMLTableCellElement`). The tree
//! algorithms live in `ae-dom::tables`; this module owns the Web IDL receiver
//! brand checks, `optional long` conversions, live `HTMLCollection` wrappers,
//! and error translation through [`Interp::dom_host_call`].

use ae_gc::{Gc, GcError, GcScope};

use super::dom::HTML_NAMESPACE_URI;
use super::{Fail, Interp, Val, host};
use crate::cell::JsCell;
use crate::native::{DOM_HTML_COLLECTION_PROTO_ROOT, Method, def_dom_accessor, install_enumerable};

pub(crate) const N_TABLE_CAPTION: u32 = 5200;
pub(crate) const N_TABLE_CAPTION_SET: u32 = 5201;
pub(crate) const N_TABLE_CREATE_CAPTION: u32 = 5202;
pub(crate) const N_TABLE_DELETE_CAPTION: u32 = 5203;
pub(crate) const N_TABLE_HEAD: u32 = 5204;
pub(crate) const N_TABLE_HEAD_SET: u32 = 5205;
pub(crate) const N_TABLE_CREATE_HEAD: u32 = 5206;
pub(crate) const N_TABLE_DELETE_HEAD: u32 = 5207;
pub(crate) const N_TABLE_FOOT: u32 = 5208;
pub(crate) const N_TABLE_FOOT_SET: u32 = 5209;
pub(crate) const N_TABLE_CREATE_FOOT: u32 = 5210;
pub(crate) const N_TABLE_DELETE_FOOT: u32 = 5211;
pub(crate) const N_TABLE_CREATE_BODY: u32 = 5212;
pub(crate) const N_TABLE_BODIES: u32 = 5213;
pub(crate) const N_TABLE_ROWS: u32 = 5214;
pub(crate) const N_TABLE_INSERT_ROW: u32 = 5215;
pub(crate) const N_TABLE_DELETE_ROW: u32 = 5216;
pub(crate) const N_SECTION_ROWS: u32 = 5217;
pub(crate) const N_SECTION_INSERT_ROW: u32 = 5218;
pub(crate) const N_SECTION_DELETE_ROW: u32 = 5219;
pub(crate) const N_ROW_ROW_INDEX: u32 = 5220;
pub(crate) const N_ROW_SECTION_INDEX: u32 = 5221;
pub(crate) const N_ROW_CELLS: u32 = 5222;
pub(crate) const N_ROW_INSERT_CELL: u32 = 5223;
pub(crate) const N_ROW_DELETE_CELL: u32 = 5224;
pub(crate) const N_CELL_CELL_INDEX: u32 = 5225;

/// Whether `id` belongs to the HTML table natives.
pub(crate) fn owns(id: u32) -> bool {
    (N_TABLE_CAPTION..=N_CELL_CELL_INDEX).contains(&id)
}

/// Dispatches the HTML table native calls.
pub(crate) fn call<'gc>(
    vm: &mut Interp<'gc>,
    id: u32,
    this: Val<'gc>,
    args: &[Val<'gc>],
) -> Result<Val<'gc>, Fail<'gc>> {
    let arg = |index: usize| args.get(index).copied().unwrap_or_else(Val::undef);
    match id {
        N_TABLE_CAPTION => vm.table_caption(this),
        N_TABLE_CAPTION_SET => vm.set_table_caption(this, arg(0)),
        N_TABLE_CREATE_CAPTION => vm.table_create_caption(this),
        N_TABLE_DELETE_CAPTION => vm.table_delete_caption(this),
        N_TABLE_HEAD => vm.table_head(this),
        N_TABLE_HEAD_SET => vm.set_table_head(this, arg(0)),
        N_TABLE_CREATE_HEAD => vm.table_create_head(this),
        N_TABLE_DELETE_HEAD => vm.table_delete_head(this),
        N_TABLE_FOOT => vm.table_foot(this),
        N_TABLE_FOOT_SET => vm.set_table_foot(this, arg(0)),
        N_TABLE_CREATE_FOOT => vm.table_create_foot(this),
        N_TABLE_DELETE_FOOT => vm.table_delete_foot(this),
        N_TABLE_CREATE_BODY => vm.table_create_body(this),
        N_TABLE_BODIES => vm.table_bodies_collection(this),
        N_TABLE_ROWS => vm.table_rows_collection(this),
        N_TABLE_INSERT_ROW => vm.table_insert_row(this, args, 0),
        N_TABLE_DELETE_ROW => vm.table_delete_row(this, args, 0),
        N_SECTION_ROWS => vm.table_section_rows_collection(this),
        N_SECTION_INSERT_ROW => vm.table_section_insert_row(this, args, 0),
        N_SECTION_DELETE_ROW => vm.table_section_delete_row(this, args, 0),
        N_ROW_ROW_INDEX => vm.table_row_index(this),
        N_ROW_SECTION_INDEX => vm.table_row_section_index(this),
        N_ROW_CELLS => vm.table_row_cells_collection(this),
        N_ROW_INSERT_CELL => vm.table_row_insert_cell(this, args, 0),
        N_ROW_DELETE_CELL => vm.table_row_delete_cell(this, args, 0),
        N_CELL_CELL_INDEX => vm.table_cell_index(this),
        _ => Err(host("unknown HTML table native id")),
    }
}

/// Installs the table interface prototype members.
pub(crate) fn install<'gc>(
    scope: &mut GcScope<'gc>,
    table_proto: Gc<'gc, JsCell>,
    section_proto: Gc<'gc, JsCell>,
    row_proto: Gc<'gc, JsCell>,
    cell_proto: Gc<'gc, JsCell>,
    object_proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
) -> Result<(), GcError> {
    for (name, getter, setter) in [
        ("caption", N_TABLE_CAPTION, Some(N_TABLE_CAPTION_SET)),
        ("tHead", N_TABLE_HEAD, Some(N_TABLE_HEAD_SET)),
        ("tFoot", N_TABLE_FOOT, Some(N_TABLE_FOOT_SET)),
        ("tBodies", N_TABLE_BODIES, None),
        ("rows", N_TABLE_ROWS, None),
    ] {
        def_dom_accessor(scope, table_proto, name, getter, setter, function_proto)?;
    }
    install_enumerable(
        scope,
        table_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "createCaption",
                id: N_TABLE_CREATE_CAPTION,
                length: 0,
            },
            Method {
                name: "deleteCaption",
                id: N_TABLE_DELETE_CAPTION,
                length: 0,
            },
            Method {
                name: "createTHead",
                id: N_TABLE_CREATE_HEAD,
                length: 0,
            },
            Method {
                name: "deleteTHead",
                id: N_TABLE_DELETE_HEAD,
                length: 0,
            },
            Method {
                name: "createTFoot",
                id: N_TABLE_CREATE_FOOT,
                length: 0,
            },
            Method {
                name: "deleteTFoot",
                id: N_TABLE_DELETE_FOOT,
                length: 0,
            },
            Method {
                name: "createTBody",
                id: N_TABLE_CREATE_BODY,
                length: 0,
            },
            Method {
                name: "insertRow",
                id: N_TABLE_INSERT_ROW,
                length: 0,
            },
            Method {
                name: "deleteRow",
                id: N_TABLE_DELETE_ROW,
                length: 1,
            },
        ],
    )?;

    def_dom_accessor(
        scope,
        section_proto,
        "rows",
        N_SECTION_ROWS,
        None,
        function_proto,
    )?;
    install_enumerable(
        scope,
        section_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "insertRow",
                id: N_SECTION_INSERT_ROW,
                length: 0,
            },
            Method {
                name: "deleteRow",
                id: N_SECTION_DELETE_ROW,
                length: 1,
            },
        ],
    )?;

    for (name, getter) in [
        ("rowIndex", N_ROW_ROW_INDEX),
        ("sectionRowIndex", N_ROW_SECTION_INDEX),
        ("cells", N_ROW_CELLS),
    ] {
        def_dom_accessor(scope, row_proto, name, getter, None, function_proto)?;
    }
    install_enumerable(
        scope,
        row_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "insertCell",
                id: N_ROW_INSERT_CELL,
                length: 0,
            },
            Method {
                name: "deleteCell",
                id: N_ROW_DELETE_CELL,
                length: 1,
            },
        ],
    )?;

    def_dom_accessor(
        scope,
        cell_proto,
        "cellIndex",
        N_CELL_CELL_INDEX,
        None,
        function_proto,
    )?;
    Ok(())
}

impl<'gc> Interp<'gc> {
    /// The receiver's element handle, requiring an HTML element with one of
    /// `allowed` local names (Web IDL interface brand check).
    fn table_receiver(&mut self, this: Val<'gc>, allowed: &[&str]) -> Result<u64, Fail<'gc>> {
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

    fn table_receiver_handle(&mut self, this: Val<'gc>) -> Result<u64, Fail<'gc>> {
        self.table_receiver(this, &["table"])
    }

    fn section_receiver_handle(&mut self, this: Val<'gc>) -> Result<u64, Fail<'gc>> {
        self.table_receiver(this, &["thead", "tbody", "tfoot"])
    }

    fn row_receiver_handle(&mut self, this: Val<'gc>) -> Result<u64, Fail<'gc>> {
        self.table_receiver(this, &["tr"])
    }

    fn cell_receiver_handle(&mut self, this: Val<'gc>) -> Result<u64, Fail<'gc>> {
        self.table_receiver(this, &["td", "th"])
    }

    /// Converts an omitted/`undefined` `optional long` to its default, or
    /// applies the Web IDL `long` conversion (ECMA-262 `ToNumber`, truncate,
    /// modulo 2^32 into signed range).
    fn table_optional_long(
        &mut self,
        args: &[Val<'gc>],
        index: usize,
        default: i32,
    ) -> Result<i32, Fail<'gc>> {
        let Some(&value) = args.get(index) else {
            return Ok(default);
        };
        if self.is_undefined(value) {
            return Ok(default);
        }
        let number = self.to_number(value)?;
        if !number.is_finite() || number == 0.0 {
            return Ok(0);
        }
        let modulo = number.trunc().rem_euclid(4_294_967_296.0);
        let signed = if modulo >= 2_147_483_648.0 {
            modulo - 4_294_967_296.0
        } else {
            modulo
        };
        #[allow(clippy::cast_possible_truncation)]
        Ok(signed as i32)
    }

    /// A nullable `HTMLTableCaptionElement` setter argument.
    fn table_caption_argument(&mut self, value: Val<'gc>) -> Result<Option<u64>, Fail<'gc>> {
        if self.is_null(value) || self.is_undefined(value) {
            return Ok(None);
        }
        let handle = self.dom_node_argument(value)?;
        let namespace = self.dom_host_call(|host| host.namespace_uri(handle))?;
        let name = self.dom_host_call(|host| host.local_name(handle))?;
        if namespace.as_deref() != Some(HTML_NAMESPACE_URI) || name != "caption" {
            return Err(self.type_error("parameter 1 is not of type 'HTMLTableCaptionElement'"));
        }
        Ok(Some(handle))
    }

    /// A nullable table-section setter argument.
    fn table_section_argument(&mut self, value: Val<'gc>) -> Result<Option<u64>, Fail<'gc>> {
        if self.is_null(value) || self.is_undefined(value) {
            return Ok(None);
        }
        let handle = self.dom_node_argument(value)?;
        let node_type = self.dom_host_call(|host| host.node_type(handle))?;
        if node_type != 1 {
            return Err(self.type_error("parameter 1 is not of type 'HTMLTableSectionElement'"));
        }
        let namespace = self.dom_host_call(|host| host.namespace_uri(handle))?;
        let name = self.dom_host_call(|host| host.local_name(handle))?;
        if namespace.as_deref() != Some(HTML_NAMESPACE_URI)
            || !matches!(name.as_str(), "thead" | "tbody" | "tfoot")
        {
            return Err(self.type_error("parameter 1 is not of type 'HTMLTableSectionElement'"));
        }
        Ok(Some(handle))
    }

    fn table_wrap_optional(&mut self, handle: Option<u64>) -> Result<Val<'gc>, Fail<'gc>> {
        match handle {
            Some(handle) => self.dom_wrap(handle),
            None => Ok(Val::null()),
        }
    }

    fn table_caption(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let table = self.table_receiver_handle(this)?;
        let caption = self.dom_host_call(|host| host.table_caption(table))?;
        self.table_wrap_optional(caption)
    }

    fn set_table_caption(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let table = self.table_receiver_handle(this)?;
        let caption = self.table_caption_argument(value)?;
        self.dom_host_call(|host| host.set_table_caption(table, caption))?;
        Ok(Val::undef())
    }

    fn table_create_caption(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let table = self.table_receiver_handle(this)?;
        let caption = self.dom_host_call(|host| host.create_table_caption(table))?;
        self.dom_wrap(caption)
    }

    fn table_delete_caption(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let table = self.table_receiver_handle(this)?;
        self.dom_host_call(|host| host.delete_table_caption(table))?;
        Ok(Val::undef())
    }

    fn table_head(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let table = self.table_receiver_handle(this)?;
        let head = self.dom_host_call(|host| host.table_head(table))?;
        self.table_wrap_optional(head)
    }

    fn set_table_head(&mut self, this: Val<'gc>, value: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let table = self.table_receiver_handle(this)?;
        let head = self.table_section_argument(value)?;
        self.dom_host_call(|host| host.set_table_head(table, head))?;
        Ok(Val::undef())
    }

    fn table_create_head(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let table = self.table_receiver_handle(this)?;
        let head = self.dom_host_call(|host| host.create_table_head(table))?;
        self.dom_wrap(head)
    }

    fn table_delete_head(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let table = self.table_receiver_handle(this)?;
        self.dom_host_call(|host| host.delete_table_head(table))?;
        Ok(Val::undef())
    }

    fn table_foot(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let table = self.table_receiver_handle(this)?;
        let foot = self.dom_host_call(|host| host.table_foot(table))?;
        self.table_wrap_optional(foot)
    }

    fn set_table_foot(&mut self, this: Val<'gc>, value: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let table = self.table_receiver_handle(this)?;
        let foot = self.table_section_argument(value)?;
        self.dom_host_call(|host| host.set_table_foot(table, foot))?;
        Ok(Val::undef())
    }

    fn table_create_foot(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let table = self.table_receiver_handle(this)?;
        let foot = self.dom_host_call(|host| host.create_table_foot(table))?;
        self.dom_wrap(foot)
    }

    fn table_delete_foot(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let table = self.table_receiver_handle(this)?;
        self.dom_host_call(|host| host.delete_table_foot(table))?;
        Ok(Val::undef())
    }

    fn table_create_body(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let table = self.table_receiver_handle(this)?;
        let body = self.dom_host_call(|host| host.create_table_body(table))?;
        self.dom_wrap(body)
    }

    fn table_bodies_collection(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let table = self.table_receiver_handle(this)?;
        self.dom_cached_collection(
            table,
            'B',
            super::dom::COLLECTION_TABLE_BODIES,
            DOM_HTML_COLLECTION_PROTO_ROOT,
            1,
        )
    }

    fn table_rows_collection(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let table = self.table_receiver_handle(this)?;
        self.dom_cached_collection(
            table,
            'R',
            super::dom::COLLECTION_TABLE_ROWS,
            DOM_HTML_COLLECTION_PROTO_ROOT,
            1,
        )
    }

    fn table_section_rows_collection(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let section = self.section_receiver_handle(this)?;
        self.dom_cached_collection(
            section,
            'S',
            super::dom::COLLECTION_SECTION_ROWS,
            DOM_HTML_COLLECTION_PROTO_ROOT,
            1,
        )
    }

    fn table_row_cells_collection(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let row = self.row_receiver_handle(this)?;
        self.dom_cached_collection(
            row,
            'C',
            super::dom::COLLECTION_ROW_CELLS,
            DOM_HTML_COLLECTION_PROTO_ROOT,
            1,
        )
    }

    fn table_insert_row(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
        index: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let table = self.table_receiver_handle(this)?;
        let row_index = self.table_optional_long(args, index, -1)?;
        let row = self.dom_host_call(|host| host.table_insert_row(table, row_index))?;
        self.dom_wrap(row)
    }

    fn table_delete_row(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
        index: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let table = self.table_receiver_handle(this)?;
        let row_index = self.table_optional_long(args, index, -1)?;
        self.dom_host_call(|host| host.table_delete_row(table, row_index))?;
        Ok(Val::undef())
    }

    fn table_section_insert_row(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
        index: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let section = self.section_receiver_handle(this)?;
        let row_index = self.table_optional_long(args, index, -1)?;
        let row = self.dom_host_call(|host| host.table_section_insert_row(section, row_index))?;
        self.dom_wrap(row)
    }

    fn table_section_delete_row(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
        index: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let section = self.section_receiver_handle(this)?;
        let row_index = self.table_optional_long(args, index, -1)?;
        self.dom_host_call(|host| host.table_section_delete_row(section, row_index))?;
        Ok(Val::undef())
    }

    fn table_row_index(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let row = self.row_receiver_handle(this)?;
        let index = self.dom_host_call(|host| host.table_row_index(row))?;
        Ok(Val::number(f64::from(index)))
    }

    fn table_row_section_index(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let row = self.row_receiver_handle(this)?;
        let index = self.dom_host_call(|host| host.table_row_section_index(row))?;
        Ok(Val::number(f64::from(index)))
    }

    fn table_row_insert_cell(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
        index: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let row = self.row_receiver_handle(this)?;
        let cell_index = self.table_optional_long(args, index, -1)?;
        let cell = self.dom_host_call(|host| host.table_row_insert_cell(row, cell_index))?;
        self.dom_wrap(cell)
    }

    fn table_row_delete_cell(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
        index: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let row = self.row_receiver_handle(this)?;
        let cell_index = self.table_optional_long(args, index, -1)?;
        self.dom_host_call(|host| host.table_row_delete_cell(row, cell_index))?;
        Ok(Val::undef())
    }

    fn table_cell_index(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.cell_receiver_handle(this)?;
        let index = self.dom_host_call(|host| host.table_cell_index(cell))?;
        Ok(Val::number(f64::from(index)))
    }
}

#[cfg(test)]
mod tests {
    use crate::cell::KIND_DOM_NODE;

    #[test]
    fn table_native_ids_are_in_the_dedicated_range() {
        assert_eq!(KIND_DOM_NODE, 42);
        assert!(super::owns(super::N_TABLE_CAPTION));
        assert!(super::owns(super::N_CELL_CELL_INDEX));
        assert!(!super::owns(super::N_TABLE_CAPTION - 1));
        assert!(!super::owns(super::N_CELL_CELL_INDEX + 1));
    }
}
