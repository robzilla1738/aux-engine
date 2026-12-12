//! CSS Font Loading 3 §3.4 and §4. Each Document owns one FontFaceSet.
//! Font selection is synchronous in the rendering host, but the initial
//! promise stays pending until its layout and resource loads have finished.

use super::exec_run::fail_gc;
use super::{Fail, Interp, Val, host};
use crate::cell::{JsCell, KIND_DOM_EVENT_TARGET};

impl<'gc> Interp<'gc> {
    /// Spec: CSS Font Loading 3 §4, Document.fonts.
    pub(crate) fn document_fonts(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let document = self.dom_document_handle(this)?;
        let cache = self.dom_cache_value()?;
        let sets = self.get_str(cache, "fontSets")?;
        let id = document.to_string();
        let cached = self.get_str(sets, &id)?;
        if !self.is_undefined(cached) {
            return Ok(cached);
        }

        let active = self.dom_host_call_raw(|host| Ok(host.handle_of_document()))?;
        let proto = self
            .get_str(sets, "prototype")?
            .cell
            .ok_or_else(|| host("missing FontFaceSet prototype"))?;
        let key = self.dom_event_target_allocate_key()?;
        let promise = self.new_async_promise()?;
        let set = self.alloc_with(|token| {
            let mut object = JsCell::blank(KIND_DOM_EVENT_TARGET);
            object.proto = token.field(proto);
            object.target = token.field(promise);
            object.text.clone_from(&key);
            object
        })?;
        let value = Val::from_cell(set);
        self.set_str(sets, &id, value, true)?;
        self.set_str(cache, &key, value, true)?;
        if document == active {
            self.set_str(sets, "pending", value, true)?;
        } else {
            // Detached documents have no browsing context or layout to wait for.
            self.resolve_promise(promise, value)?;
        }
        Ok(value)
    }

    /// Spec: CSS Font Loading 3 §3.4. The internal promise remains reachable
    /// even if script replaces the public accessor or freezes the set.
    pub(crate) fn font_set_ready(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        if let Some(set) = this.cell
            && self.kind(set)? == KIND_DOM_EVENT_TARGET
            && let Some(promise) = self
                .scope
                .read_field(set, |object| &object.target)
                .map_err(fail_gc)?
        {
            return Ok(Val::from_cell(promise));
        }
        Err(self.type_error("Illegal invocation"))
    }

    /// Spec: CSS Font Loading 3 §3.4. Drop the host borrow before resolving:
    /// getting a thenable or running reactions can synchronously mutate the DOM.
    pub(super) fn settle_document_fonts(&mut self) -> Result<bool, Fail<'gc>> {
        if self.dom_host.is_none() {
            return Ok(false);
        }
        let cache = self.dom_cache_value()?;
        let sets = self.get_str(cache, "fontSets")?;
        let set = self.get_str(sets, "pending")?;
        if self.is_undefined(set) {
            return Ok(false);
        }
        self.dom_host_call_raw(|host| host.update_font_layout())?;
        let promise = self
            .font_set_ready(set)?
            .cell
            .ok_or_else(|| host("missing font promise"))?;
        self.set_str(sets, "pending", Val::undef(), true)?;
        self.resolve_promise(promise, set)?;
        self.drain_microtasks()?;
        Ok(true)
    }
}
