//! CSSOM §6.2. Live, tree-scoped style sheet lists and their members.

use super::{
    COLLECTION_STYLE_SHEETS, DOM_CACHE_ROOT, Fail, Gc, Interp, JsCell, NODE_TYPE_DOCUMENT, PKey,
    Val, fail_gc,
};
use crate::cell::KIND_DOM_STYLE_SHEET;
use crate::exec::cssom::SHEET_CONSTRUCTED;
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
        if self.scope.get(cell).map_err(fail_gc)?.iter_index() == COLLECTION_STYLE_SHEETS {
            self.dom_sheet_wrap(handle)
        } else {
            self.dom_wrap(handle)
        }
    }

    pub(crate) fn dom_sheet_wrap(&mut self, owner: u64) -> Result<Val<'gc>, Fail<'gc>> {
        let cache = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_CACHE_ROOT)
            .map_err(fail_gc)?;
        let key = format!("sheet{owner}");
        let cached = self.get_str(Val::from_cell(cache), &key)?;
        if let Some(existing_cell) = cached.cell
            && !self.is_undefined(cached)
        {
            self.cssom_ensure_dom_sheet_initialized(existing_cell, owner)?;
            return Ok(cached);
        }
        let proto = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_STYLE_SHEET_PROTO_ROOT)
            .map_err(fail_gc)?;
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_DOM_STYLE_SHEET);
            cell.set_proto(token.field(proto));
            cell.set_text(owner.to_string());
            cell
        })?;
        self.cssom_ensure_dom_sheet_initialized(cell, owner)?;
        let value = Val::from_cell(cell);
        self.def_val(cache, &PKey::Str(key.into()), value, true, false, true)?;
        Ok(value)
    }

    fn dom_sheet_cell(&mut self, this: Val<'gc>) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.kind(cell)? != KIND_DOM_STYLE_SHEET {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(cell)
    }

    /// Spec: CSSOM §6.2.1. Disabling a sheet preserves its list position.
    pub(crate) fn dom_sheet_disabled(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.dom_sheet_cell(this)?;
        let (mode, local_disabled) = {
            let view = self.scope.get(cell).map_err(fail_gc)?;
            (view.primitive_id(), view.iter_done())
        };
        if mode == SHEET_CONSTRUCTED {
            return Ok(Val::bool(local_disabled));
        }
        let owner = self.dom_cell_handle(cell)?;
        match self.dom_host_call(|host| host.style_sheet_disabled(owner))? {
            Some(flag) => Ok(Val::bool(flag)),
            None => Ok(Val::bool(local_disabled)),
        }
    }

    pub(crate) fn dom_set_sheet_disabled(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.dom_sheet_cell(this)?;
        let disabled = self.to_boolean(value)?;
        let mode = self.scope.get(cell).map_err(fail_gc)?.primitive_id();
        self.scope
            .mutate_cell(cell, |c, _| {
                c.set_iter_done(disabled);
            })
            .map_err(fail_gc)?;
        if mode == SHEET_CONSTRUCTED {
            self.cssom_sync_all_adopted_sheets()?;
            return Ok(Val::undef());
        }
        let owner = self.dom_cell_handle(cell)?;
        if self
            .dom_host_call(|host| host.style_sheet_disabled(owner))?
            .is_some()
        {
            self.dom_host_call(|host| host.set_style_sheet_disabled(owner, disabled))?;
        }
        Ok(Val::undef())
    }

    pub(crate) fn dom_sheet_owner_node(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.dom_sheet_cell(this)?;
        if self.scope.get(cell).map_err(fail_gc)?.primitive_id() == SHEET_CONSTRUCTED {
            return Ok(Val::null());
        }
        let owner = self.dom_cell_handle(cell)?;
        if self
            .dom_host_call(|host| host.style_sheet_disabled(owner))?
            .is_none()
        {
            return Ok(Val::null());
        }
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
