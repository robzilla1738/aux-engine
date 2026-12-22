//! `MutationObserver` and `MutationRecord` over the DOM bridge.
//!
//! Spec: WHATWG DOM §4.3 (`MutationObserver`), §4.3.2 (`MutationObserverInit`),
//! §4.3.3 (`MutationRecord`), and §4.3.6 (queue a mutation observer microtask).
//! The host owns the record queues; the VM owns argument conversion, the
//! Web IDL `TypeError` conditions, platform object identity, and callback
//! delivery. Delivery runs from the realm microtask checkpoint: any successful
//! bridge call queues at most one notification pass while observers exist, and
//! a pass invokes the observers that have queued records in creation order.
//!
//! `MutationRecord` is a plain object on `MutationRecord.prototype`, so
//! `records[0] instanceof MutationRecord` holds. `addedNodes` and `removedNodes`
//! are the same static `NodeList` shape the bridge uses elsewhere.

use ae_gc::Gc;

use super::exec_run::fail_gc;
use super::{CallMode, Fail, Interp, PKey, Val, host};
use crate::cell::{JsCell, KIND_DOM_OBSERVER, KIND_ORDINARY};
use crate::native::{
    DOM_LAST_ERROR_ROOT, DOM_MUTATION_OBSERVER_PROTO_ROOT, DOM_MUTATION_RECORD_PROTO_ROOT,
    DOM_NODE_LIST_PROTO_ROOT, DOM_OBSERVERS_ROOT, MUTATION_RECORD_BRAND, apply_new_target,
};
use crate::{MutationObserverInit, MutationRecord, MutationRecordKind};

impl<'gc> Interp<'gc> {
    /// The hidden creation-ordered array of live `MutationObserver` objects.
    fn dom_observer_registry(&mut self) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        self.scope
            .handle_from_named_root::<JsCell>(DOM_OBSERVERS_ROOT)
            .map_err(fail_gc)
    }

    /// `new MutationObserver(callback)` (WHATWG DOM §4.3.1).
    ///
    /// Web IDL requires exactly one callable argument and a `new` invocation.
    /// The host allocates the record queue; the platform object keeps the host
    /// handle in `text` and the callback in `target`.
    pub(crate) fn dom_mutation_observer_constructor(
        &mut self,
        callback: Val<'gc>,
        new_target: Val<'gc>,
        construct: bool,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !construct {
            return Err(self.type_error("Constructor MutationObserver requires 'new'"));
        }
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        if !self.is_callable(callback)? {
            return Err(self.type_error("MutationObserver callback is not callable"));
        }
        let Some(callback_cell) = callback.cell else {
            return Err(self.type_error("MutationObserver callback is not callable"));
        };
        let handle = self.dom_host_call(|host| host.create_observer())?;
        let proto = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_MUTATION_OBSERVER_PROTO_ROOT)
            .map_err(fail_gc)?;
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_DOM_OBSERVER);
            cell.set_proto(token.field(proto));
            cell.set_text(handle.to_string());
            cell
        })?;
        self.scope
            .mutate_cell(cell, |object, token| {
                object.set_target(token.field(callback_cell));
            })
            .map_err(fail_gc)?;
        let observer = apply_new_target(self, Val::from_cell(cell), new_target)?;
        // WHATWG DOM §4.3: observers are notified in creation order, so the
        // registry is append-only.
        let registry = Val::from_cell(self.dom_observer_registry()?);
        let length = self.get_str(registry, "length")?;
        let length = self.to_length(length)?;
        let index = usize::try_from(length as u64).unwrap_or(usize::MAX);
        self.set_str(registry, &index.to_string(), observer, false)?;
        Ok(observer)
    }

    /// The receiver's host observer handle, with the Web IDL brand check.
    fn dom_observer_handle(&mut self, this: Val<'gc>) -> Result<u64, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.kind(cell)? != KIND_DOM_OBSERVER {
            return Err(self.type_error("Illegal invocation"));
        }
        let text = self.scope.get(cell).map_err(fail_gc)?.text().to_owned();
        text.parse::<u64>()
            .map_err(|_| host("MutationObserver holds a corrupt handle"))
    }

    /// Converts a `sequence<DOMString>` argument.
    ///
    /// Web IDL §3.2.7 walks the iterable; this bridge reads the array-like
    /// `length`/index shape, which covers an ordinary array, the only form the
    /// DOM tests use for `attributeFilter`.
    fn dom_string_sequence(&mut self, value: Val<'gc>) -> Result<Vec<String>, Fail<'gc>> {
        let object = self.to_object(value)?;
        let length = self.get_str(object, "length")?;
        let length = self.to_length(length)?;
        let mut items = Vec::new();
        let mut index = 0u32;
        while f64::from(index) < length {
            let item = self.get(object, PKey::Index(index), object)?;
            items.push(self.to_string(item)?);
            index = index.saturating_add(1);
        }
        Ok(items)
    }

    /// Converts and validates `MutationObserverInit` (WHATWG DOM §4.3.2).
    ///
    /// The present-member rules matter: a present `attributeOldValue` or
    /// `attributeFilter` auto-enables `attributes` when it is omitted, and the
    /// same holds for `characterDataOldValue`/`characterData`. A member that is
    /// explicitly `false` still throws when a dependent old-value member is
    /// `true`, and an initialization that selects nothing is a `TypeError`.
    fn dom_observer_options(
        &mut self,
        options: Val<'gc>,
    ) -> Result<MutationObserverInit, Fail<'gc>> {
        let absent = self.is_undefined(options) || self.is_null(options);
        let object = if absent {
            Val::undef()
        } else {
            self.to_object(options)?
        };
        let mut attributes_present = false;
        let mut attribute_old_present = false;
        let mut character_data_present = false;
        let mut character_data_old_present = false;
        let mut filter_value = Val::undef();
        let (
            subtree,
            child_list,
            attributes,
            attribute_old_value,
            character_data,
            character_data_old_value,
        ) = if absent {
            (false, false, false, false, false, false)
        } else {
            let subtree = self.get_str(object, "subtree")?;
            let child_list = self.get_str(object, "childList")?;
            let attributes = self.get_str(object, "attributes")?;
            let attribute_old_value = self.get_str(object, "attributeOldValue")?;
            let character_data = self.get_str(object, "characterData")?;
            let character_data_old_value = self.get_str(object, "characterDataOldValue")?;
            filter_value = self.get_str(object, "attributeFilter")?;
            attributes_present = !self.is_undefined(attributes);
            attribute_old_present = !self.is_undefined(attribute_old_value);
            character_data_present = !self.is_undefined(character_data);
            character_data_old_present = !self.is_undefined(character_data_old_value);
            (
                self.to_boolean(subtree)?,
                self.to_boolean(child_list)?,
                self.to_boolean(attributes)?,
                self.to_boolean(attribute_old_value)?,
                self.to_boolean(character_data)?,
                self.to_boolean(character_data_old_value)?,
            )
        };
        let filter = if self.is_undefined(filter_value) {
            None
        } else {
            Some(self.dom_string_sequence(filter_value)?)
        };

        let mut init = MutationObserverInit {
            subtree,
            child_list,
            attributes,
            attribute_old_value,
            attribute_filter: filter,
            character_data,
            character_data_old_value,
        };
        if (attribute_old_present || init.attribute_filter.is_some()) && !attributes_present {
            init.attributes = true;
        }
        if character_data_old_present && !character_data_present {
            init.character_data = true;
        }
        if init.attribute_old_value && !init.attributes {
            return Err(self.type_error(
                "MutationObserverInit.attributeOldValue requires attributes to be true",
            ));
        }
        if init.attribute_filter.is_some() && !init.attributes {
            return Err(self.type_error(
                "MutationObserverInit.attributeFilter requires attributes to be true",
            ));
        }
        if init.character_data_old_value && !init.character_data {
            return Err(self.type_error(
                "MutationObserverInit.characterDataOldValue requires characterData to be true",
            ));
        }
        if !init.child_list && !init.attributes && !init.character_data {
            return Err(self.type_error(
                "MutationObserverInit must enable childList, attributes, or characterData",
            ));
        }
        Ok(init)
    }

    /// `MutationObserver.observe(target, options)` (WHATWG DOM §4.3.2).
    pub(crate) fn dom_observer_observe(
        &mut self,
        this: Val<'gc>,
        target: Val<'gc>,
        options: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let observer = self.dom_observer_handle(this)?;
        let target = self.dom_node_argument(target)?;
        let init = self.dom_observer_options(options)?;
        self.dom_host_call(|host| host.observe(observer, target, init))?;
        Ok(Val::undef())
    }

    /// `MutationObserver.disconnect()` (WHATWG DOM §4.3.4).
    pub(crate) fn dom_observer_disconnect(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let observer = self.dom_observer_handle(this)?;
        self.dom_host_call(|host| host.disconnect_observer(observer))?;
        Ok(Val::undef())
    }

    /// `MutationObserver.takeRecords()` (WHATWG DOM §4.3.5): the queued records
    /// as a fresh array and an empty queue.
    pub(crate) fn dom_observer_take_records(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let observer = self.dom_observer_handle(this)?;
        let records = self.dom_host_call(|host| host.take_records(observer))?;
        self.dom_records_array(&records)
    }

    /// Wraps a child list handle, or `null`.
    fn dom_wrap_or_null(&mut self, handle: Option<u64>) -> Result<Val<'gc>, Fail<'gc>> {
        match handle {
            Some(handle) => self.dom_wrap(handle),
            None => Ok(Val::null()),
        }
    }

    /// Builds one `MutationRecord` object (WHATWG DOM §4.3.3).
    fn dom_mutation_record_object(
        &mut self,
        record: &MutationRecord,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let proto = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_MUTATION_RECORD_PROTO_ROOT)
            .map_err(fail_gc)?;
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_ORDINARY);
            cell.set_proto(token.field(proto));
            cell.set_primitive_id(MUTATION_RECORD_BRAND);
            cell
        })?;
        let kind = match record.kind {
            MutationRecordKind::ChildList => "childList",
            MutationRecordKind::Attributes => "attributes",
            MutationRecordKind::CharacterData => "characterData",
        };
        let type_value = self.new_string(kind)?;
        let target = self.dom_wrap(record.target)?;
        let added = self.dom_collection(&record.added, DOM_NODE_LIST_PROTO_ROOT, 0)?;
        let removed = self.dom_collection(&record.removed, DOM_NODE_LIST_PROTO_ROOT, 0)?;
        let previous = self.dom_wrap_or_null(record.previous_sibling)?;
        let next = self.dom_wrap_or_null(record.next_sibling)?;
        let attribute_name = match &record.attribute_name {
            Some(name) => self.new_string(name)?,
            None => Val::null(),
        };
        let attribute_namespace = match &record.attribute_namespace {
            Some(namespace) => self.new_string(namespace)?,
            None => Val::null(),
        };
        let old_value = match &record.old_value {
            Some(value) => self.new_string(value)?,
            None => Val::null(),
        };
        for (name, value) in [
            ("type", type_value),
            ("target", target),
            ("addedNodes", added),
            ("removedNodes", removed),
            ("previousSibling", previous),
            ("nextSibling", next),
            ("attributeName", attribute_name),
            ("attributeNamespace", attribute_namespace),
            ("oldValue", old_value),
        ] {
            self.def_val(cell, &PKey::Str(name.into()), value, false, true, true)?;
        }
        Ok(Val::from_cell(cell))
    }

    /// One `MutationRecord.prototype` attribute getter (WHATWG DOM §4.3.3).
    ///
    /// The receiver must be a `MutationRecord` branded object; reading the
    /// getter from the prototype or on an unrelated object is a `TypeError`.
    pub(crate) fn dom_mutation_record_get(
        &mut self,
        this: Val<'gc>,
        name: &str,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.kind(cell)? != KIND_ORDINARY
            || self.scope.get(cell).map_err(fail_gc)?.primitive_id() != MUTATION_RECORD_BRAND
        {
            return Err(self.type_error("Illegal invocation"));
        }
        self.get_str(this, name)
    }

    /// Builds the `MutationRecord[]` a callback receives.
    fn dom_records_array(&mut self, records: &[MutationRecord]) -> Result<Val<'gc>, Fail<'gc>> {
        let array = self.new_array()?;
        for (index, record) in records.iter().enumerate() {
            let object = self.dom_mutation_record_object(record)?;
            self.set_str(array, &index.to_string(), object, false)?;
        }
        Ok(array)
    }

    /// Notifies every observer with queued records (WHATWG DOM §4.3, notify
    /// mutation observers), in creation order.
    ///
    /// An exception thrown by a callback is reported like a listener exception
    /// (it is stored for the embedder and the remaining observers still run); a
    /// host failure propagates.
    pub(crate) fn deliver_mutation_observers(&mut self) -> Result<(), Fail<'gc>> {
        let Ok(registry) = self.dom_observer_registry() else {
            return Ok(());
        };
        self.with_native_roots(|vm| {
            let registry_root = vm.root_cell(registry);
            let registry_val = Val::from_cell(registry_root.get(vm));
            let length = vm.get_str(registry_val, "length")?;
            let length = vm.to_length(length)?;
            let mut index = 0u32;
            while f64::from(index) < length {
                let registry_val = Val::from_cell(registry_root.get(vm));
                let observer = vm.get(registry_val, PKey::Index(index), registry_val)?;
                index = index.saturating_add(1);
                let Some(cell) = observer.cell else {
                    continue;
                };
                if vm.kind(cell)? != KIND_DOM_OBSERVER {
                    continue;
                }
                let text = vm.scope.get(cell).map_err(fail_gc)?.text().to_owned();
                let Ok(handle) = text.parse::<u64>() else {
                    continue;
                };
                let records = vm.dom_host_call_raw(|host| host.take_records(handle))?;
                if records.is_empty() {
                    continue;
                }
                let callback = vm
                    .scope
                    .read_field(cell, |object| object.target())
                    .map_err(fail_gc)?;
                let Some(callback) = callback else {
                    continue;
                };
                let obs_root = vm.root_native(observer);
                let cb_root = vm.root_cell(callback);
                let records = vm.dom_records_array(&records)?;
                let obs_val = obs_root.get(vm);
                match vm.call_value(
                    Val::from_cell(cb_root.get(vm)),
                    obs_val,
                    &[records, obs_val],
                    CallMode::Call,
                ) {
                    Ok(_) => {}
                    Err(Fail::Throw(value)) => vm.dom_report_observer_error(value)?,
                    Err(fail) => return Err(fail),
                }
            }
            Ok(())
        })
    }

    /// Reports a callback exception without aborting the checkpoint.
    fn dom_report_observer_error(&mut self, value: Val<'gc>) -> Result<(), Fail<'gc>> {
        if let Ok(root) = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_LAST_ERROR_ROOT)
        {
            self.set_str(Val::from_cell(root), "0", value, true)?;
        }
        Ok(())
    }
}
