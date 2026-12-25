//! CSS Font Loading 3 §3.4 and §4. Each Document owns one FontFaceSet.
//! Font selection is synchronous in the rendering host, but the initial
//! promise stays pending until its layout and resource loads have finished.

use ae_css::parser::{serialize_component_values, trim_whitespace_slice};
use ae_gc::Gc;

use super::exec_run::fail_gc;
use super::web_platform::{FONT_FACE_ATTRIBUTES, new_font_face};
use super::{CallMode, Fail, Interp, Val, host};
use crate::cell::{JsCell, KIND_DOM_EVENT_TARGET};

impl<'gc> Interp<'gc> {
    fn require_font_face_set(&mut self, this: Val<'gc>) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        if let Some(set) = this.cell
            && self.kind(set)? == KIND_DOM_EVENT_TARGET
            && self
                .scope
                .read_field(set, |object| object.target())
                .map_err(fail_gc)?
                .is_some()
        {
            return Ok(set);
        }
        Err(self.type_error("Illegal invocation"))
    }

    fn font_set_items(&mut self, set: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let items = self.get_str(set, "\0faces")?;
        if !self.is_undefined(items) {
            return Ok(items);
        }
        let fresh = self.new_array()?;
        self.set_str(set, "\0faces", fresh, true)?;
        Ok(fresh)
    }

    fn array_length(&mut self, array: Val<'gc>) -> Result<usize, Fail<'gc>> {
        let length = self.get_str(array, "length")?;
        Ok(usize::try_from(self.to_index(length)?).unwrap_or(0))
    }

    /// The set's members: a fresh array of the document's CSS-connected faces
    /// in cascade order, followed by the faces script added.
    ///
    /// Spec: CSS Font Loading 3 §4.2.
    fn font_set_members(&mut self, set: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.with_native_roots(|vm| {
            let set_root = vm.root_native(set);
            let members = vm.new_array()?;
            let members_root = vm.root_native(members);
            vm.append_connected_faces(set_root.get(vm), members_root.get(vm))?;
            let added = vm.font_set_items(set_root.get(vm))?;
            let added_root = vm.root_native(added);
            for index in 0..vm.array_length(added_root.get(vm))? {
                let face = vm.get_str(added_root.get(vm), &index.to_string())?;
                let len = vm.array_length(members_root.get(vm))?;
                vm.create_data_str(members_root.get(vm), &len.to_string(), face)?;
            }
            Ok(members_root.get(vm))
        })
    }

    /// Appends one `FontFace` per usable `@font-face` rule of the set's
    /// document. The face is kept on its rule object, so it keeps its identity
    /// for as long as the rule exists.
    fn append_connected_faces(&mut self, set: Val<'gc>, out: Val<'gc>) -> Result<(), Fail<'gc>> {
        if self.dom_host.is_none() {
            return Ok(());
        }
        let id = self.get_str(set, "\0document")?;
        let id = self.to_string(id)?;
        let document = id
            .parse::<u64>()
            .map_err(|_| host("FontFaceSet lost its document"))?;
        let owners = self.dom_host_call(|host| host.style_sheet_owners(document))?;
        let rules = self.new_array()?;
        let rules_root = self.root_native(rules);
        for owner in owners {
            let sheet = self.dom_sheet_wrap(owner)?;
            let sheet_root = self.root_native(sheet);
            let disabled = self.dom_sheet_disabled(sheet_root.get(self))?;
            if self.as_bool(disabled) != Some(true) {
                self.sheet_font_face_rules(sheet_root.get(self), rules_root.get(self))?;
            }
        }
        for index in 0..self.array_length(rules_root.get(self))? {
            let rule = self.get_str(rules_root.get(self), &index.to_string())?;
            let rule_root = self.root_native(rule);
            let mut face = self.get_str(rule_root.get(self), "\0fontFace")?;
            if self.is_undefined(face) {
                let Some(values) = self.font_face_rule_values(rule_root.get(self))? else {
                    continue;
                };
                face = new_font_face(self, &values, None)?;
                self.set_str(rule_root.get(self), "\0fontFace", face, true)?;
            }
            let len = self.array_length(out)?;
            self.create_data_str(out, &len.to_string(), face)?;
        }
        Ok(())
    }

    /// The `FontFace` attribute values of one `@font-face` rule, or `None` when
    /// it names no family or no source and so defines no face.
    fn font_face_rule_values(&mut self, rule: Val<'gc>) -> Result<Option<Vec<String>>, Fail<'gc>> {
        let Some(cell) = rule.cell else {
            return Ok(None);
        };
        let text = self.scope.get(cell).map_err(fail_gc)?.text().to_owned();
        let declarations = ae_css::parser::parse_declaration_list(&text);
        let declared = |name: &str| {
            declarations
                .iter()
                .rev()
                .find(|declaration| declaration.name.eq_ignore_ascii_case(name))
                .map(|declaration| {
                    serialize_component_values(trim_whitespace_slice(&declaration.value))
                })
        };
        let Some(family) = declared("font-family") else {
            return Ok(None);
        };
        if declared("src").is_none() {
            return Ok(None);
        }
        let mut values = vec![family.trim_matches(['"', '\'']).to_owned()];
        for (_, descriptor, default) in FONT_FACE_ATTRIBUTES.into_iter().skip(1) {
            values.push(declared(descriptor).unwrap_or_else(|| default.to_owned()));
        }
        Ok(Some(values))
    }

    /// `get FontFaceSet.prototype.size` (CSS Font Loading 3 §3.1).
    pub(crate) fn font_set_size(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.require_font_face_set(this)?;
        let items = self.font_set_members(this)?;
        let len = self.length_of_array_like(items)?;
        Ok(Val::number(len))
    }

    /// `get FontFaceSet.prototype.status` (CSS Font Loading 3 §3.1).
    pub(crate) fn font_set_status(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.require_font_face_set(this)?;
        self.new_string("loaded")
    }

    /// `FontFaceSet.prototype.has(value)` (CSS Font Loading 3 §3.1).
    pub(crate) fn font_set_has(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.require_font_face_set(this)?;
        let items = self.font_set_members(this)?;
        let len_val = self.get_str(items, "length")?;
        let len = usize::try_from(self.to_index(len_val)?).unwrap_or(0);
        for i in 0..len {
            let entry = self.get_str(items, &i.to_string())?;
            if self.same_value_zero(entry, value)? {
                return Ok(Val::bool(true));
            }
        }
        Ok(Val::bool(false))
    }

    /// `FontFaceSet.prototype.add(font)` (CSS Font Loading 3 §3.1).
    pub(crate) fn font_set_add(
        &mut self,
        this: Val<'gc>,
        face: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.require_font_face_set(this)?;
        self.with_native_roots(|vm| {
            let this_root = vm.root_native(this);
            let face_root = vm.root_native(face);
            let connected = vm.new_array()?;
            let connected_root = vm.root_native(connected);
            vm.append_connected_faces(this_root.get(vm), connected_root.get(vm))?;
            for index in 0..vm.array_length(connected_root.get(vm))? {
                let entry = vm.get_str(connected_root.get(vm), &index.to_string())?;
                if vm.same_value_zero(entry, face_root.get(vm))? {
                    return Err(vm.dom_exception(
                        "InvalidModificationError",
                        "The FontFace is already connected to a CSS rule",
                    ));
                }
            }
            let already = vm.font_set_has(this_root.get(vm), face_root.get(vm))?;
            if vm.as_bool(already) != Some(true) {
                let items = vm.font_set_items(this_root.get(vm))?;
                let items_root = vm.root_native(items);
                let len_val = vm.get_str(items_root.get(vm), "length")?;
                let len = usize::try_from(vm.to_index(len_val)?).unwrap_or(0);
                vm.create_data_str(items_root.get(vm), &len.to_string(), face_root.get(vm))?;
            }
            Ok(this_root.get(vm))
        })
    }

    /// `FontFaceSet.prototype.delete(font)` (CSS Font Loading 3 §3.1).
    pub(crate) fn font_set_delete(
        &mut self,
        this: Val<'gc>,
        face: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.require_font_face_set(this)?;
        self.with_native_roots(|vm| {
            let this_root = vm.root_native(this);
            let face_root = vm.root_native(face);
            let items = vm.font_set_items(this_root.get(vm))?;
            let items_root = vm.root_native(items);
            let len_val = vm.get_str(items_root.get(vm), "length")?;
            let len = usize::try_from(vm.to_index(len_val)?).unwrap_or(0);
            let fresh = vm.new_array()?;
            let fresh_root = vm.root_native(fresh);
            let mut removed = false;
            let mut out_idx = 0usize;
            for i in 0..len {
                let entry = vm.get_str(items_root.get(vm), &i.to_string())?;
                if !removed && vm.same_value_zero(entry, face_root.get(vm))? {
                    removed = true;
                    continue;
                }
                vm.create_data_str(fresh_root.get(vm), &out_idx.to_string(), entry)?;
                out_idx += 1;
            }
            if removed {
                vm.set_str(this_root.get(vm), "\0faces", fresh_root.get(vm), true)?;
            }
            Ok(Val::bool(removed))
        })
    }

    /// `FontFaceSet.prototype.clear()` (CSS Font Loading 3 §3.1).
    pub(crate) fn font_set_clear(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.require_font_face_set(this)?;
        let fresh = self.new_array()?;
        self.set_str(this, "\0faces", fresh, true)?;
        Ok(Val::undef())
    }

    /// `FontFaceSet.prototype.forEach(callback, thisArg)` (CSS Font Loading 3 §3.1).
    pub(crate) fn font_set_for_each(
        &mut self,
        this: Val<'gc>,
        callback: Val<'gc>,
        this_arg: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.require_font_face_set(this)?;
        if !self.is_callable(callback)? {
            return Err(self.type_error("FontFaceSet.forEach callback is not callable"));
        }
        self.with_native_roots(|vm| {
            let this_root = vm.root_native(this);
            let cb_root = vm.root_native(callback);
            let ta_root = vm.root_native(this_arg);
            let items = vm.font_set_members(this_root.get(vm))?;
            let items_root = vm.root_native(items);
            let len_val = vm.get_str(items_root.get(vm), "length")?;
            let len = usize::try_from(vm.to_index(len_val)?).unwrap_or(0);
            for i in 0..len {
                let entry = vm.get_str(items_root.get(vm), &i.to_string())?;
                vm.call_value(
                    cb_root.get(vm),
                    ta_root.get(vm),
                    &[entry, entry, this_root.get(vm)],
                    CallMode::Call,
                )?;
            }
            Ok(Val::undef())
        })
    }

    /// `FontFaceSet.prototype.values` / `keys` / `entries` / `[Symbol.iterator]` (CSS Font Loading 3 §3.1).
    pub(crate) fn font_set_iter(
        &mut self,
        this: Val<'gc>,
        method: &str,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.require_font_face_set(this)?;
        let items = self.font_set_members(this)?;
        let iter_fn = self.get_str(items, method)?;
        self.call_value(iter_fn, items, &[], CallMode::Call)
    }

    /// `FontFaceSet.prototype.check(font, text)` (CSS Font Loading 3 §3.5).
    pub(crate) fn font_set_check(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.require_font_face_set(this)?;
        Ok(Val::bool(true))
    }

    /// `FontFaceSet.prototype.load(font, text)` (CSS Font Loading 3 §3.5).
    pub(crate) fn font_set_load(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.require_font_face_set(this)?;
        let promise = self.new_async_promise()?;
        let empty = self.new_array()?;
        self.resolve_promise(promise, empty)?;
        Ok(Val::from_cell(promise))
    }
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
            object.set_proto(token.field(proto));
            object.set_target(token.field(promise));
            object.assign_text(&key);
            object
        })?;
        let value = Val::from_cell(set);
        let document_id = self.new_string(&id)?;
        self.set_str(value, "\0document", document_id, true)?;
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
                .read_field(set, |object| object.target())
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
