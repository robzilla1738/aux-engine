//! CSSOM §6.2. Live, tree-scoped style sheet lists and their members.

use super::{
    COLLECTION_STYLE_SHEETS, DOM_CACHE_ROOT, Fail, Gc, Interp, JsCell, NODE_TYPE_DOCUMENT, PKey,
    Val, fail_gc,
};
use crate::cell::KIND_DOM_STYLE_SHEET;
use crate::native::{DOM_STYLE_SHEET_LIST_PROTO_ROOT, DOM_STYLE_SHEET_PROTO_ROOT};

impl<'gc> Interp<'gc> {
    /// Spec: CSSOM §6.2.3. One list per document or shadow root.
    pub(crate) fn dom_style_sheets(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let root = self.dom_handle(this)?;
        if self.dom_host_call(|host| host.node_type(root))? != NODE_TYPE_DOCUMENT
            && self
                .dom_host_call(|host| host.shadow_root_info(root))?
                .is_none()
        {
            return Err(self.type_error("Illegal invocation"));
        }
        self.dom_cached_collection(
            root,
            'S',
            COLLECTION_STYLE_SHEETS,
            DOM_STYLE_SHEET_LIST_PROTO_ROOT,
            0,
        )
    }

    pub(super) fn dom_collection_member(
        &mut self,
        cell: Gc<'gc, JsCell>,
        handle: u64,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if self.scope.get(cell).map_err(fail_gc)?.iter_index == COLLECTION_STYLE_SHEETS {
            self.dom_sheet_wrap(handle)
        } else {
            self.dom_wrap(handle)
        }
    }

    fn dom_sheet_wrap(&mut self, owner: u64) -> Result<Val<'gc>, Fail<'gc>> {
        let cache = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_CACHE_ROOT)
            .map_err(fail_gc)?;
        let key = format!("sheet{owner}");
        let cached = self.get_str(Val::from_cell(cache), &key)?;
        if !self.is_undefined(cached) {
            return Ok(cached);
        }
        let proto = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_STYLE_SHEET_PROTO_ROOT)
            .map_err(fail_gc)?;
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_DOM_STYLE_SHEET);
            cell.proto = token.field(proto);
            cell.text = owner.to_string();
            cell
        })?;
        let value = Val::from_cell(cell);
        self.def_val(cache, &PKey::Str(key), value, true, false, false)?;
        Ok(value)
    }

    fn dom_sheet_owner_handle(&mut self, this: Val<'gc>) -> Result<u64, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.kind(cell)? != KIND_DOM_STYLE_SHEET {
            return Err(self.type_error("Illegal invocation"));
        }
        self.dom_cell_handle(cell)
    }

    /// Spec: CSSOM §6.2.1. Disabling a sheet preserves its list position.
    pub(crate) fn dom_sheet_disabled(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let owner = self.dom_sheet_owner_handle(this)?;
        let flag = self.dom_host_call(|host| host.style_sheet_disabled(owner))?;
        Ok(Val::bool(flag.unwrap_or(false)))
    }

    pub(crate) fn dom_set_sheet_disabled(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let owner = self.dom_sheet_owner_handle(this)?;
        let disabled = self.to_boolean(value)?;
        self.dom_host_call(|host| host.set_style_sheet_disabled(owner, disabled))?;
        Ok(Val::undef())
    }

    pub(crate) fn dom_sheet_owner_node(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let owner = self.dom_sheet_owner_handle(this)?;
        self.dom_wrap(owner)
    }

    /// Spec: CSSOM §6.2.4, the `LinkStyle` mixin.
    pub(crate) fn dom_element_sheet(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let owner = self.dom_handle(this)?;
        if self
            .dom_host_call(|host| host.style_sheet_disabled(owner))?
            .is_none()
        {
            return Ok(Val::null());
        }
        self.dom_sheet_wrap(owner)
    }
}
