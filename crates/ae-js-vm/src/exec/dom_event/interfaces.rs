use super::*;

impl<'gc> Interp<'gc> {
    /// The `on<type>` content attribute handler for one path step, if any.
    ///
    /// Spec: WHATWG HTML §8.1.8.1. Only an element owns content attributes, and
    /// only a content attribute is compiled here: the IDL `on<type>` slot keeps
    /// its existing host-fire paths (`fire_element_load`,
    /// `fire_transition_end_event`) rather than being compiled a second time at
    /// dispatch. The function is cached in [`DOM_EVENT_HANDLER_ROOT`] keyed by
    /// handle and type, and compiled once per source text.
    pub(super) fn dom_event_invoke_handler(
        &mut self,
        event: Val<'gc>,
        key: &str,
        current: Val<'gc>,
        type_name: &str,
    ) -> Result<(), Fail<'gc>> {
        if key == WINDOW_TARGET_KEY || super::dom_events_target::dom_key_is_event_target(key) {
            return Ok(());
        }
        let Ok(handle) = key.parse::<u64>() else {
            return Ok(());
        };
        if !Self::dom_event_handler_type_is_attributable(type_name) {
            return Ok(());
        }
        if self.dom_host_call_raw(|host| host.node_type(handle))? != NODE_TYPE_ELEMENT {
            return Ok(());
        }
        if self.dom_has_active_idl_handler(key, type_name)?
            || self.dom_idl_handler_overridden(key, type_name)?
        {
            return Ok(());
        }
        let attr_name = format!("on{}", type_name.to_ascii_lowercase());
        let Some(handler) = self.dom_event_handler_content(handle, type_name, &attr_name)? else {
            return Ok(());
        };
        let handler = self.root_native(handler);
        let event_root = self.root_native(event);
        let this = self.root_native(current);
        let result = self.call_value(
            handler.get(self),
            this.get(self),
            &[event_root.get(self)],
            CallMode::Call,
        );
        match result {
            Ok(value) => {
                // Spec: WHATWG HTML §8.1.8.1, event handler processing: a
                // handler that returns the boolean `false` cancels the event.
                // This is the legacy `return false` behavior; a non-boolean
                // completion has no effect.
                if self.as_bool(value) == Some(false) {
                    let cell = self.dom_event_argument(event)?;
                    if self.dom_event_flag(cell, FLAG_CANCELABLE)? {
                        self.dom_event_set_flag(cell, FLAG_DEFAULT_PREVENTED, true)?;
                    }
                }
            }
            // A handler exception is recorded as data and dispatch continues,
            // exactly like a listener exception.
            Err(Fail::Throw(value)) => self.dom_record_listener_error(value)?,
            Err(fail) => return Err(fail),
        }
        Ok(())
    }

    /// Whether the element at `handle` carries the content attribute
    /// `attr_name`.
    ///
    /// The host fire paths use this to let a content attribute own the handler:
    /// [`Self::fire_element_load`] and [`Self::fire_transition_end_event`] invoke
    /// the IDL property only when the attribute is absent, because a body or
    /// frameset attribute forwards to the same window slot and the attribute is
    /// otherwise compiled and run by the dispatch's AT_TARGET bubble step.
    pub(crate) fn dom_event_handler_attribute_present(
        &mut self,
        handle: u64,
        attr_name: &str,
    ) -> Result<bool, Fail<'gc>> {
        let node_type = self.dom_host_call_raw(|host| host.node_type(handle))?;
        if node_type != NODE_TYPE_ELEMENT {
            return Ok(false);
        }
        Ok(self
            .dom_host_call_raw(|host| host.get_attribute(handle, attr_name))?
            .is_some())
    }

    /// Compiles (or reuses) the handler in one element's `on<type>` content
    /// attribute.
    ///
    /// Spec: WHATWG HTML §8.1.8.1: the attribute value is compiled as a function
    /// body in global scope, with `event` as the argument and `this` bound by the
    /// caller. A body that does not compile leaves the handler null, and the
    /// failure is cached with its source so the same broken body is not compiled
    /// again on every dispatch.
    pub(crate) fn dom_event_handler_content(
        &mut self,
        handle: u64,
        type_name: &str,
        attr_name: &str,
    ) -> Result<Option<Val<'gc>>, Fail<'gc>> {
        let Some(source) = self.dom_host_call_raw(|host| host.get_attribute(handle, attr_name))?
        else {
            return Ok(None);
        };
        let cache = self.dom_event_handler_cache()?;
        let key = Self::dom_event_handler_key(handle, type_name);
        let entry = self.get_str(cache, &key)?;
        if entry.cell.is_some() {
            let cached = self.get_str(entry, "source")?;
            if self.primitive_string(cached)?.as_deref() == Some(source.as_str()) {
                let handler = self.get_str(entry, "handler")?;
                return if self.is_callable(handler)? {
                    Ok(Some(handler))
                } else {
                    Ok(None)
                };
            }
        }
        let compiled = self.dom_compile_handler(&source)?;
        let entry = self.new_object()?;
        let source_value = self.new_string(&source)?;
        let handler_value = compiled.unwrap_or(Val::null());
        self.set_str(entry, "source", source_value, true)?;
        self.set_str(entry, "handler", handler_value, true)?;
        self.set_str(cache, &key, entry, true)?;
        Ok(compiled)
    }

    pub(super) fn dom_listener_registry(&mut self) -> Result<Val<'gc>, Fail<'gc>> {
        let root = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_LISTENERS_ROOT)
            .map_err(fail_gc)?;
        Ok(Val::from_cell(root))
    }

    pub(crate) fn dom_listener_count(&mut self, registry: Val<'gc>) -> Result<usize, Fail<'gc>> {
        let raw = self.get_str(registry, "length")?;
        let length = self.to_number(raw)?;
        Ok(usize::try_from(value::to_uint32(length)).unwrap_or(0))
    }

    /// Hidden `(key, type)` bucket map stored on `DOM_LISTENERS_ROOT` so
    /// listener lookups are O(1) instead of scanning every listener in the
    /// realm. Backfills lazily when a snapshot predates the bucket map.
    pub(super) fn dom_listener_buckets(
        &mut self,
        registry: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let existing = self.get_str(registry, "\0buckets")?;
        if existing.cell.is_some() {
            return Ok(existing);
        }
        self.with_native_roots(|vm| {
            let reg_root = vm.root_native(registry);
            let buckets_cell = vm.alloc_with(|_| JsCell::blank(crate::cell::KIND_ORDINARY))?;
            let buckets_root = vm.root_native(Val::from_cell(buckets_cell));
            if let Some(reg_cell) = reg_root.get(vm).cell {
                vm.def_val(
                    reg_cell,
                    &PKey::Str("\0buckets".into()),
                    buckets_root.get(vm),
                    true,
                    false,
                    true,
                )?;
            }
            let length = vm.dom_listener_count(reg_root.get(vm))?;
            for index in 0..length {
                let record = vm.get_str(reg_root.get(vm), &index.to_string())?;
                if record.cell.is_none() {
                    continue;
                }
                let rec_root = vm.root_native(record);
                let rec_key = vm.dom_record_string(rec_root.get(vm), 0)?;
                let rec_type = vm.dom_record_string(rec_root.get(vm), 1)?;
                vm.dom_listener_bucket_append(
                    buckets_root.get(vm),
                    &rec_key,
                    &rec_type,
                    rec_root.get(vm),
                )?;
            }
            Ok(buckets_root.get(vm))
        })
    }

    fn dom_listener_bucket_append(
        &mut self,
        buckets: Val<'gc>,
        key: &str,
        type_name: &str,
        record: Val<'gc>,
    ) -> Result<(), Fail<'gc>> {
        self.with_native_roots(|vm| {
            let buckets_root = vm.root_native(buckets);
            let rec_root = vm.root_native(record);
            let bucket_key = format!("{key}\0{type_name}");
            let mut bucket = vm.get_str(buckets_root.get(vm), &bucket_key)?;
            if bucket.cell.is_none() {
                bucket = vm.new_array()?;
                let b_root = vm.root_native(bucket);
                if let Some(bc) = buckets_root.get(vm).cell {
                    vm.def_val(
                        bc,
                        &PKey::Str(bucket_key.into()),
                        b_root.get(vm),
                        true,
                        false,
                        true,
                    )?;
                }
                bucket = b_root.get(vm);
            }
            let b_root = vm.root_native(bucket);
            let len = vm.dom_listener_count(b_root.get(vm))?;
            vm.create_data_str(b_root.get(vm), &len.to_string(), rec_root.get(vm))?;
            Ok(())
        })
    }

    pub(crate) fn dom_listener_bucket_push(
        &mut self,
        registry: Val<'gc>,
        key: &str,
        type_name: &str,
        record: Val<'gc>,
    ) -> Result<(), Fail<'gc>> {
        self.with_native_roots(|vm| {
            let reg_root = vm.root_native(registry);
            let rec_root = vm.root_native(record);
            let buckets = vm.dom_listener_buckets(reg_root.get(vm))?;
            vm.dom_listener_bucket_append(buckets, key, type_name, rec_root.get(vm))
        })
    }

    /// Re-keys any event listeners attached to `old_key` onto `new_key` when a
    /// DOM node is adopted into another document (WHATWG DOM §4.2.3).
    pub(crate) fn dom_listeners_rebind_target(
        &mut self,
        old_key: &str,
        new_key: &str,
    ) -> Result<(), Fail<'gc>> {
        let registry = self.dom_listener_registry()?;
        let count = self.dom_listener_count(registry)?;
        if count == 0 {
            return Ok(());
        }
        self.with_native_roots(|vm| {
            let reg_root = vm.root_native(registry);
            let new_key_val = vm.new_string(new_key)?;
            let new_key_root = vm.root_native(new_key_val);
            for index in 0..count {
                let record = vm.get_str(reg_root.get(vm), &index.to_string())?;
                if record.cell.is_none() {
                    continue;
                }
                if vm.dom_record_string(record, 0)? != old_key {
                    continue;
                }
                let type_name = vm.dom_record_string(record, 1)?;
                vm.with_native_roots(|vm| {
                    let rec_root = vm.root_native(record);
                    vm.set_str(rec_root.get(vm), "0", new_key_root.get(vm), true)?;
                    vm.dom_listener_bucket_push(
                        reg_root.get(vm),
                        new_key,
                        &type_name,
                        rec_root.get(vm),
                    )
                })?;
            }
            Ok(())
        })
    }

    /// `[key, type, callback, flags, signal]` records for one target key and type.
    pub(crate) fn dom_listener_snapshot(
        &mut self,
        key: &str,
        type_name: &str,
    ) -> Result<Vec<Val<'gc>>, Fail<'gc>> {
        let registry = self.dom_listener_registry()?;
        let buckets = self.dom_listener_buckets(registry)?;
        let bucket_key = format!("{key}\0{type_name}");
        let bucket = self.get_str(buckets, &bucket_key)?;
        if bucket.cell.is_none() {
            return Ok(Vec::new());
        }
        let length = self.dom_listener_count(bucket)?;
        let mut records = Vec::with_capacity(length);
        for index in 0..length {
            let record = self.get_str(bucket, &index.to_string())?;
            if record.cell.is_some() {
                records.push(record);
            }
        }
        Ok(records)
    }

    fn dom_record_string(&mut self, record: Val<'gc>, index: usize) -> Result<String, Fail<'gc>> {
        let value = self.get_str(record, &index.to_string())?;
        Ok(self.primitive_string(value)?.unwrap_or_default())
    }

    pub(crate) fn dom_record_flags(&mut self, record: Val<'gc>) -> Result<u32, Fail<'gc>> {
        let value = self.get_str(record, RECORD_FLAGS_SLOT)?;
        let number = self.to_number(value)?;
        Ok(value::to_uint32(number))
    }

    pub(crate) fn dom_set_record_flags(
        &mut self,
        record: Val<'gc>,
        flags: u32,
    ) -> Result<(), Fail<'gc>> {
        self.set_str(
            record,
            RECORD_FLAGS_SLOT,
            Val::number(f64::from(flags)),
            true,
        )
    }

    /// Callback-interface conversion for an `EventListener`.
    ///
    /// Spec: WHATWG Web IDL §3.2.24 (callback interface types). Every object is
    /// accepted; the `handleEvent` lookup happens per dispatch, so an object
    /// without the member is a valid listener whose invocation throws a
    /// reported TypeError. A nullish callback makes `addEventListener` a no-op.
    pub(super) fn dom_listener_callback(
        &mut self,
        callback: Val<'gc>,
    ) -> Result<Option<Val<'gc>>, Fail<'gc>> {
        if self.is_nullish(callback) {
            return Ok(None);
        }
        if self.is_object(callback)? {
            return Ok(Some(callback));
        }
        Err(self.type_error("parameter 2 is not of type 'EventListener'"))
    }

    /// The ancestor chain from `target` through its root, target first.
    pub(super) fn dom_ancestor_path(&mut self, target: u64) -> Result<Vec<u64>, Fail<'gc>> {
        let mut path = vec![target];
        let mut current = target;
        while let Some(parent) = self.dom_host_call(|host| host.parent(current))? {
            path.push(parent);
            current = parent;
        }
        Ok(path)
    }

    /// Stores one hidden UI-event member (writable, non-enumerable, configurable).
    ///
    /// Spec: UI Events §5.2–§5.8. Hidden storage keeps prototype accessors
    /// authoritative while preserving GC-traced values such as `view`.
    pub(in crate::exec) fn dom_ui_store(
        &mut self,
        cell: Gc<'gc, JsCell>,
        key: &str,
        value: Val<'gc>,
    ) -> Result<(), Fail<'gc>> {
        self.def_val(cell, &PKey::Str(key.into()), value, true, false, true)
    }

    /// Reads one hidden UI-event member; missing storage answers `undefined` so
    /// getters can substitute the interface default.
    pub(in crate::exec) fn dom_ui_load(
        &mut self,
        this: Val<'gc>,
        key: &str,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.dom_event_cell(this)?;
        let value = self.get_str(Val::from_cell(cell), key)?;
        Ok(value)
    }

    /// `view` conversion (UI Events §5.2, `Window?`): `null`/`undefined` stay
    /// null, the realm global passes through, anything else is a `TypeError`.
    fn dom_ui_view(&mut self, value: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        if self.is_null(value) || self.is_undefined(value) {
            return Ok(Val::null());
        }
        let window = self.window_object()?;
        if self.same_value(value, window)? {
            return Ok(window);
        }
        Err(self.type_error("The provided value is not of type 'Window'"))
    }

    /// Reads an optional dictionary member as a number, defaulting to `default`.
    fn dom_ui_number(
        &mut self,
        dictionary: Option<Val<'gc>>,
        name: &str,
        default: f64,
    ) -> Result<f64, Fail<'gc>> {
        let Some(dictionary) = dictionary else {
            return Ok(default);
        };
        let value = self.get_str(dictionary, name)?;
        if self.is_undefined(value) {
            return Ok(default);
        }
        self.to_number(value)
    }

    /// Reads an optional dictionary member as a boolean, defaulting to `default`.
    fn dom_ui_bool(
        &mut self,
        dictionary: Val<'gc>,
        has_dictionary: bool,
        name: &str,
        default: bool,
    ) -> Result<bool, Fail<'gc>> {
        if !has_dictionary {
            return Ok(default);
        }
        let value = self.get_str(dictionary, name)?;
        if self.is_undefined(value) {
            return Ok(default);
        }
        self.to_boolean(value)
    }

    /// Reads an optional dictionary member as a string, defaulting to `default`.
    fn dom_ui_string(
        &mut self,
        dictionary: Val<'gc>,
        has_dictionary: bool,
        name: &str,
        default: &str,
    ) -> Result<String, Fail<'gc>> {
        if !has_dictionary {
            return Ok(default.to_owned());
        }
        let value = self.get_str(dictionary, name)?;
        if self.is_undefined(value) {
            return Ok(default.to_owned());
        }
        self.to_string(value)
    }

    /// Reads an optional dictionary member as a nullable event target.
    /// `null`/`undefined` stay null; any other value is stored as-is so
    /// `relatedTarget` keeps object identity (Node, Window, or EventTarget).
    fn dom_ui_related(
        &mut self,
        dictionary: Val<'gc>,
        has_dictionary: bool,
        name: &str,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !has_dictionary {
            return Ok(Val::null());
        }
        let value = self.get_str(dictionary, name)?;
        if self.is_null(value) || self.is_undefined(value) {
            return Ok(Val::null());
        }
        Ok(value)
    }

    /// Shared `EventInit` triple plus the `composed` flag.
    pub(in crate::exec) fn dom_ui_flags(
        &mut self,
        dictionary: Option<Val<'gc>>,
    ) -> Result<(bool, bool, bool), Fail<'gc>> {
        let Some(dictionary) = dictionary else {
            return Ok((false, false, false));
        };
        Ok((
            self.dom_dictionary_bool(dictionary, "bubbles")?,
            self.dom_dictionary_bool(dictionary, "cancelable")?,
            self.dom_dictionary_bool(dictionary, "composed")?,
        ))
    }

    /// Allocates one `KIND_DOM_EVENT` cell with the given prototype, flags,
    /// and `type_name`, attaches `isTrusted`, and stores the timestamp.
    pub(in crate::exec) fn dom_event_alloc_with_proto(
        &mut self,
        type_name: &str,
        bubbles: bool,
        cancelable: bool,
        composed: bool,
        proto: Gc<'gc, JsCell>,
    ) -> Result<(Gc<'gc, JsCell>, Val<'gc>), Fail<'gc>> {
        let mut flags = FLAG_INITIALIZED;
        if bubbles {
            flags |= FLAG_BUBBLES;
        }
        if cancelable {
            flags |= FLAG_CANCELABLE;
        }
        if composed {
            flags |= FLAG_COMPOSED;
        }
        let time_stamp = self.dom_event_next_time_stamp()?;
        let cell = self.alloc_with(|token| {
            let mut object = JsCell::blank(KIND_DOM_EVENT);
            object.set_proto(token.field(proto));
            object.set_primitive_id(flags);
            object.assign_text(type_name);
            object.set_number(time_stamp);
            object
        })?;
        let event = Val::from_cell(cell);
        self.dom_event_attach_own_is_trusted(event)?;
        Ok((cell, event))
    }

    /// Allocates one `KIND_DOM_EVENT` cell under `proto_root` with `flags` and
    /// `type_name`, attaches the shared `isTrusted` accessor, and stores the
    /// deterministic timestamp.
    pub(super) fn dom_ui_alloc(
        &mut self,
        type_name: &str,
        bubbles: bool,
        cancelable: bool,
        composed: bool,
        proto_root: &str,
    ) -> Result<(Gc<'gc, JsCell>, Val<'gc>), Fail<'gc>> {
        let proto = self
            .scope
            .handle_from_named_root::<JsCell>(proto_root)
            .map_err(fail_gc)?;
        let mut flags = 0;
        if bubbles {
            flags |= FLAG_BUBBLES;
        }
        if cancelable {
            flags |= FLAG_CANCELABLE;
        }
        if composed {
            flags |= FLAG_COMPOSED;
        }
        flags |= FLAG_INITIALIZED;
        if proto_root == crate::native::DOM_MOUSE_EVENT_PROTO_ROOT {
            flags |= FLAG_MOUSE_EVENT;
        }
        let time_stamp = self.dom_event_next_time_stamp()?;
        let cell = self.alloc_with(|token| {
            let mut object = JsCell::blank(KIND_DOM_EVENT);
            object.set_proto(token.field(proto));
            object.set_primitive_id(flags);
            object.assign_text(type_name);
            object.set_number(time_stamp);
            object
        })?;
        let event = Val::from_cell(cell);
        self.dom_event_attach_own_is_trusted(event)?;
        Ok((cell, event))
    }

    /// `new UIEvent(type, eventInitDict)` (UI Events §5.2).
    pub(crate) fn dom_ui_event_constructor(
        &mut self,
        type_arg: Val<'gc>,
        init: Val<'gc>,
        new_target: Val<'gc>,
        construct: bool,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        if !construct {
            return Err(self.type_error("Constructor UIEvent requires 'new'"));
        }
        let type_name = self.to_string(type_arg)?;
        let dictionary = self.dom_dictionary(init)?;
        let (bubbles, cancelable, composed) = self.dom_ui_flags(dictionary)?;
        let has_dictionary = dictionary.is_some();
        let view = if has_dictionary {
            let raw = self.get_str(dictionary.unwrap_or(Val::undef()), "view")?;
            if self.is_undefined(raw) {
                Val::null()
            } else {
                self.dom_ui_view(raw)?
            }
        } else {
            Val::null()
        };
        let detail = self.dom_ui_number(dictionary, "detail", 0.0)?;
        let which = self.dom_ui_number(dictionary, "which", 0.0)?;
        let (cell, event) = self.dom_ui_alloc(
            &type_name,
            bubbles,
            cancelable,
            composed,
            crate::native::DOM_UI_EVENT_PROTO_ROOT,
        )?;
        self.dom_ui_store(cell, H_VIEW, view)?;
        self.dom_ui_store(cell, H_DETAIL, Val::number(detail))?;
        self.dom_ui_store(cell, H_WHICH, Val::number(which))?;
        crate::native::apply_new_target(self, event, new_target)
    }

    /// `new FocusEvent(type, eventInitDict)` (UI Events §5.5).
    pub(crate) fn dom_focus_event_constructor(
        &mut self,
        type_arg: Val<'gc>,
        init: Val<'gc>,
        new_target: Val<'gc>,
        construct: bool,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        if !construct {
            return Err(self.type_error("Constructor FocusEvent requires 'new'"));
        }
        let type_name = self.to_string(type_arg)?;
        let dictionary = self.dom_dictionary(init)?;
        let (bubbles, cancelable, composed) = self.dom_ui_flags(dictionary)?;
        let has_dictionary = dictionary.is_some();
        let view = if has_dictionary {
            let raw = self.get_str(dictionary.unwrap_or(Val::undef()), "view")?;
            if self.is_undefined(raw) {
                Val::null()
            } else {
                self.dom_ui_view(raw)?
            }
        } else {
            Val::null()
        };
        let detail = self.dom_ui_number(dictionary, "detail", 0.0)?;
        let related = if has_dictionary {
            self.dom_ui_related(dictionary.unwrap_or(Val::undef()), true, "relatedTarget")?
        } else {
            Val::null()
        };
        let (cell, event) = self.dom_ui_alloc(
            &type_name,
            bubbles,
            cancelable,
            composed,
            crate::native::DOM_FOCUS_EVENT_PROTO_ROOT,
        )?;
        self.dom_ui_store(cell, H_VIEW, view)?;
        self.dom_ui_store(cell, H_DETAIL, Val::number(detail))?;
        self.dom_ui_store(cell, H_RELATED, related)?;
        crate::native::apply_new_target(self, event, new_target)
    }

    /// Shared modifier quadruple from an `EventModifierInit` dictionary.
    fn dom_ui_modifiers(
        &mut self,
        dictionary: Val<'gc>,
        has_dictionary: bool,
    ) -> Result<(bool, bool, bool, bool), Fail<'gc>> {
        Ok((
            self.dom_ui_bool(dictionary, has_dictionary, "ctrlKey", false)?,
            self.dom_ui_bool(dictionary, has_dictionary, "shiftKey", false)?,
            self.dom_ui_bool(dictionary, has_dictionary, "altKey", false)?,
            self.dom_ui_bool(dictionary, has_dictionary, "metaKey", false)?,
        ))
    }

    /// `new MouseEvent(type, eventInitDict)` (UI Events §5.3).
    pub(crate) fn dom_mouse_event_constructor(
        &mut self,
        type_arg: Val<'gc>,
        init: Val<'gc>,
        new_target: Val<'gc>,
        construct: bool,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        if !construct {
            return Err(self.type_error("Constructor MouseEvent requires 'new'"));
        }
        let type_name = self.to_string(type_arg)?;
        let dictionary = self.dom_dictionary(init)?;
        let (bubbles, cancelable, composed) = self.dom_ui_flags(dictionary)?;
        let has_dictionary = dictionary.is_some();
        let probe = dictionary.unwrap_or(Val::undef());
        let view = if has_dictionary {
            let raw = self.get_str(probe, "view")?;
            if self.is_undefined(raw) {
                Val::null()
            } else {
                self.dom_ui_view(raw)?
            }
        } else {
            Val::null()
        };
        let detail = self.dom_ui_number(dictionary, "detail", 0.0)?;
        let screen_x = self.dom_ui_number(dictionary, "screenX", 0.0)?;
        let screen_y = self.dom_ui_number(dictionary, "screenY", 0.0)?;
        let client_x = self.dom_ui_number(dictionary, "clientX", 0.0)?;
        let client_y = self.dom_ui_number(dictionary, "clientY", 0.0)?;
        let button = self.dom_ui_number(dictionary, "button", 0.0)?;
        let buttons = self.dom_ui_number(dictionary, "buttons", 0.0)?;
        let (ctrl, shift, alt, meta) = self.dom_ui_modifiers(probe, has_dictionary)?;
        let related = self.dom_ui_related(probe, has_dictionary, "relatedTarget")?;
        let (cell, event) = self.dom_ui_alloc(
            &type_name,
            bubbles,
            cancelable,
            composed,
            crate::native::DOM_MOUSE_EVENT_PROTO_ROOT,
        )?;
        self.dom_ui_store(cell, H_VIEW, view)?;
        self.dom_ui_store(cell, H_DETAIL, Val::number(detail))?;
        self.dom_ui_store(cell, H_SCREEN_X, Val::number(screen_x))?;
        self.dom_ui_store(cell, H_SCREEN_Y, Val::number(screen_y))?;
        self.dom_ui_store(cell, H_CLIENT_X, Val::number(client_x))?;
        self.dom_ui_store(cell, H_CLIENT_Y, Val::number(client_y))?;
        self.dom_ui_store(cell, H_BUTTON, Val::number(button))?;
        self.dom_ui_store(cell, H_BUTTONS, Val::number(buttons))?;
        self.dom_ui_store(cell, H_CTRL, Val::bool(ctrl))?;
        self.dom_ui_store(cell, H_SHIFT, Val::bool(shift))?;
        self.dom_ui_store(cell, H_ALT, Val::bool(alt))?;
        self.dom_ui_store(cell, H_META, Val::bool(meta))?;
        self.dom_ui_store(cell, H_RELATED, related)?;
        let is_drag = if let Some(target_cell) = new_target.cell {
            self.scope
                .get(target_cell)
                .map_err(|_| super::host("GC failure"))?
                .name()
                == "DragEvent"
        } else {
            false
        };
        if is_drag {
            crate::exec::data_transfer::drag_event_init(self, cell, probe, has_dictionary)?;
        }
        crate::native::apply_new_target(self, event, new_target)
    }

    /// `new WheelEvent(type, eventInitDict)` (UI Events §5.6).
    pub(crate) fn dom_wheel_event_constructor(
        &mut self,
        type_arg: Val<'gc>,
        init: Val<'gc>,
        new_target: Val<'gc>,
        construct: bool,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        if !construct {
            return Err(self.type_error("Constructor WheelEvent requires 'new'"));
        }
        let type_name = self.to_string(type_arg)?;
        let dictionary = self.dom_dictionary(init)?;
        let (bubbles, cancelable, composed) = self.dom_ui_flags(dictionary)?;
        let has_dictionary = dictionary.is_some();
        let probe = dictionary.unwrap_or(Val::undef());
        let view = if has_dictionary {
            let raw = self.get_str(probe, "view")?;
            if self.is_undefined(raw) {
                Val::null()
            } else {
                self.dom_ui_view(raw)?
            }
        } else {
            Val::null()
        };
        let detail = self.dom_ui_number(dictionary, "detail", 0.0)?;
        let delta_x = self.dom_ui_number(dictionary, "deltaX", 0.0)?;
        let delta_y = self.dom_ui_number(dictionary, "deltaY", 0.0)?;
        let delta_z = self.dom_ui_number(dictionary, "deltaZ", 0.0)?;
        let delta_mode = self.dom_ui_number(dictionary, "deltaMode", 0.0)?;
        let (ctrl, shift, alt, meta) = self.dom_ui_modifiers(probe, has_dictionary)?;
        let screen_x = self.dom_ui_number(dictionary, "screenX", 0.0)?;
        let screen_y = self.dom_ui_number(dictionary, "screenY", 0.0)?;
        let client_x = self.dom_ui_number(dictionary, "clientX", 0.0)?;
        let client_y = self.dom_ui_number(dictionary, "clientY", 0.0)?;
        let button = self.dom_ui_number(dictionary, "button", 0.0)?;
        let buttons = self.dom_ui_number(dictionary, "buttons", 0.0)?;
        let related = self.dom_ui_related(probe, has_dictionary, "relatedTarget")?;
        let (cell, event) = self.dom_ui_alloc(
            &type_name,
            bubbles,
            cancelable,
            composed,
            crate::native::DOM_WHEEL_EVENT_PROTO_ROOT,
        )?;
        self.dom_ui_store(cell, H_VIEW, view)?;
        self.dom_ui_store(cell, H_DETAIL, Val::number(detail))?;
        self.dom_ui_store(cell, H_SCREEN_X, Val::number(screen_x))?;
        self.dom_ui_store(cell, H_SCREEN_Y, Val::number(screen_y))?;
        self.dom_ui_store(cell, H_CLIENT_X, Val::number(client_x))?;
        self.dom_ui_store(cell, H_CLIENT_Y, Val::number(client_y))?;
        self.dom_ui_store(cell, H_BUTTON, Val::number(button))?;
        self.dom_ui_store(cell, H_BUTTONS, Val::number(buttons))?;
        self.dom_ui_store(cell, H_RELATED, related)?;
        self.dom_ui_store(cell, H_DELTAX, Val::number(delta_x))?;
        self.dom_ui_store(cell, H_DELTAY, Val::number(delta_y))?;
        self.dom_ui_store(cell, H_DELTAZ, Val::number(delta_z))?;
        self.dom_ui_store(cell, H_DELTAMODE, Val::number(delta_mode))?;
        self.dom_ui_store(cell, H_CTRL, Val::bool(ctrl))?;
        self.dom_ui_store(cell, H_SHIFT, Val::bool(shift))?;
        self.dom_ui_store(cell, H_ALT, Val::bool(alt))?;
        self.dom_ui_store(cell, H_META, Val::bool(meta))?;
        crate::native::apply_new_target(self, event, new_target)
    }

    /// `new KeyboardEvent(type, eventInitDict)` (UI Events §5.4).
    pub(crate) fn dom_keyboard_event_constructor(
        &mut self,
        type_arg: Val<'gc>,
        init: Val<'gc>,
        new_target: Val<'gc>,
        construct: bool,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        if !construct {
            return Err(self.type_error("Constructor KeyboardEvent requires 'new'"));
        }
        let type_name = self.to_string(type_arg)?;
        let dictionary = self.dom_dictionary(init)?;
        let (bubbles, cancelable, composed) = self.dom_ui_flags(dictionary)?;
        let has_dictionary = dictionary.is_some();
        let probe = dictionary.unwrap_or(Val::undef());
        let view = if has_dictionary {
            let raw = self.get_str(probe, "view")?;
            if self.is_undefined(raw) {
                Val::null()
            } else {
                self.dom_ui_view(raw)?
            }
        } else {
            Val::null()
        };
        let detail = self.dom_ui_number(dictionary, "detail", 0.0)?;
        let key = self.dom_ui_string(probe, has_dictionary, "key", "")?;
        let code = self.dom_ui_string(probe, has_dictionary, "code", "")?;
        let location = self.dom_ui_number(dictionary, "location", 0.0)?;
        let repeat = self.dom_ui_bool(probe, has_dictionary, "repeat", false)?;
        let is_composing = self.dom_ui_bool(probe, has_dictionary, "isComposing", false)?;
        let (ctrl, shift, alt, meta) = self.dom_ui_modifiers(probe, has_dictionary)?;
        let key_code = self.dom_ui_number(dictionary, "keyCode", 0.0)?;
        let char_code = self.dom_ui_number(dictionary, "charCode", 0.0)?;
        let which = self.dom_ui_number(dictionary, "which", 0.0)?;
        let (cell, event) = self.dom_ui_alloc(
            &type_name,
            bubbles,
            cancelable,
            composed,
            crate::native::DOM_KEYBOARD_EVENT_PROTO_ROOT,
        )?;
        let key_value = self.new_string(&key)?;
        let code_value = self.new_string(&code)?;
        self.dom_ui_store(cell, H_VIEW, view)?;
        self.dom_ui_store(cell, H_DETAIL, Val::number(detail))?;
        self.dom_ui_store(cell, H_KEY, key_value)?;
        self.dom_ui_store(cell, H_CODE, code_value)?;
        self.dom_ui_store(cell, H_LOCATION, Val::number(location))?;
        self.dom_ui_store(cell, H_REPEAT, Val::bool(repeat))?;
        self.dom_ui_store(cell, H_COMPOSING, Val::bool(is_composing))?;
        self.dom_ui_store(cell, H_CTRL, Val::bool(ctrl))?;
        self.dom_ui_store(cell, H_SHIFT, Val::bool(shift))?;
        self.dom_ui_store(cell, H_ALT, Val::bool(alt))?;
        self.dom_ui_store(cell, H_META, Val::bool(meta))?;
        self.dom_ui_store(cell, H_KEYCODE, Val::number(key_code))?;
        self.dom_ui_store(cell, H_CHARCODE, Val::number(char_code))?;
        self.dom_ui_store(cell, H_WHICH, Val::number(which))?;
        crate::native::apply_new_target(self, event, new_target)
    }

    /// `new CompositionEvent(type, eventInitDict)` (UI Events §5.7).
    pub(crate) fn dom_composition_event_constructor(
        &mut self,
        type_arg: Val<'gc>,
        init: Val<'gc>,
        new_target: Val<'gc>,
        construct: bool,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        if !construct {
            return Err(self.type_error("Constructor CompositionEvent requires 'new'"));
        }
        let type_name = self.to_string(type_arg)?;
        let dictionary = self.dom_dictionary(init)?;
        let (bubbles, cancelable, composed) = self.dom_ui_flags(dictionary)?;
        let has_dictionary = dictionary.is_some();
        let probe = dictionary.unwrap_or(Val::undef());
        let view = if has_dictionary {
            let raw = self.get_str(probe, "view")?;
            if self.is_undefined(raw) {
                Val::null()
            } else {
                self.dom_ui_view(raw)?
            }
        } else {
            Val::null()
        };
        let detail = self.dom_ui_number(dictionary, "detail", 0.0)?;
        let data = self.dom_ui_string(probe, has_dictionary, "data", "")?;
        let (cell, event) = self.dom_ui_alloc(
            &type_name,
            bubbles,
            cancelable,
            composed,
            crate::native::DOM_COMPOSITION_EVENT_PROTO_ROOT,
        )?;
        let data_value = self.new_string(&data)?;
        self.dom_ui_store(cell, H_VIEW, view)?;
        self.dom_ui_store(cell, H_DETAIL, Val::number(detail))?;
        self.dom_ui_store(cell, H_DATA, data_value)?;
        crate::native::apply_new_target(self, event, new_target)
    }

    /// `new InputEvent(type, eventInitDict)` (UI Events §5.8).
    pub(crate) fn dom_input_event_constructor(
        &mut self,
        type_arg: Val<'gc>,
        init: Val<'gc>,
        new_target: Val<'gc>,
        construct: bool,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        if !construct {
            return Err(self.type_error("Constructor InputEvent requires 'new'"));
        }
        let type_name = self.to_string(type_arg)?;
        let dictionary = self.dom_dictionary(init)?;
        let (bubbles, cancelable, composed) = self.dom_ui_flags(dictionary)?;
        let has_dictionary = dictionary.is_some();
        let probe = dictionary.unwrap_or(Val::undef());
        let view = if has_dictionary {
            let raw = self.get_str(probe, "view")?;
            if self.is_undefined(raw) {
                Val::null()
            } else {
                self.dom_ui_view(raw)?
            }
        } else {
            Val::null()
        };
        let detail = self.dom_ui_number(dictionary, "detail", 0.0)?;
        let is_composing = self.dom_ui_bool(probe, has_dictionary, "isComposing", false)?;
        let input_type = self.dom_ui_string(probe, has_dictionary, "inputType", "")?;
        let data_value = if !has_dictionary {
            Val::null()
        } else {
            let raw = self.get_str(probe, "data")?;
            if self.is_undefined(raw) || self.is_null(raw) {
                Val::null()
            } else {
                raw
            }
        };
        let (cell, event) = self.dom_ui_alloc(
            &type_name,
            bubbles,
            cancelable,
            composed,
            crate::native::DOM_INPUT_EVENT_PROTO_ROOT,
        )?;
        let input_type_value = self.new_string(&input_type)?;
        self.dom_ui_store(cell, H_VIEW, view)?;
        self.dom_ui_store(cell, H_DETAIL, Val::number(detail))?;
        self.dom_ui_store(cell, H_DATA, data_value)?;
        self.dom_ui_store(cell, H_COMPOSING, Val::bool(is_composing))?;
        self.dom_ui_store(cell, H_INPUT_TYPE, input_type_value)?;
        crate::native::apply_new_target(self, event, new_target)
    }

    /// `new ErrorEvent(type, eventInitDict)` (HTML §7.5.2).
    pub(crate) fn dom_error_event_constructor(
        &mut self,
        type_arg: Val<'gc>,
        init: Val<'gc>,
        new_target: Val<'gc>,
        construct: bool,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        if !construct {
            return Err(self.type_error("Constructor ErrorEvent requires 'new'"));
        }
        let type_name = self.to_string(type_arg)?;
        let dictionary = self.dom_dictionary(init)?;
        let (bubbles, cancelable, composed) = self.dom_ui_flags(dictionary)?;
        let has_dictionary = dictionary.is_some();
        let probe = dictionary.unwrap_or(Val::undef());
        let message = self.dom_ui_string(probe, has_dictionary, "message", "")?;
        let filename = self.dom_ui_string(probe, has_dictionary, "filename", "")?;
        let lineno = self.dom_ui_number(dictionary, "lineno", 0.0)?;
        let colno = self.dom_ui_number(dictionary, "colno", 0.0)?;
        let error = if !has_dictionary {
            Val::undef()
        } else {
            let raw = self.get_str(probe, "error")?;
            if self.is_undefined(raw) {
                Val::undef()
            } else {
                raw
            }
        };
        let (cell, event) = self.dom_ui_alloc(
            &type_name,
            bubbles,
            cancelable,
            composed,
            crate::native::DOM_ERROR_EVENT_PROTO_ROOT,
        )?;
        let message_value = self.new_string(&message)?;
        let filename_value = self.new_string(&filename)?;
        self.dom_ui_store(cell, H_MESSAGE, message_value)?;
        self.dom_ui_store(cell, H_FILENAME, filename_value)?;
        self.dom_ui_store(cell, H_LINENO, Val::number(lineno))?;
        self.dom_ui_store(cell, H_COLNO, Val::number(colno))?;
        self.dom_ui_store(cell, H_ERROR, error)?;
        crate::native::apply_new_target(self, event, new_target)
    }

    /// `new TouchEvent(type, eventInitDict)` (Touch Events §5.1, minimal).
    ///
    /// Only the `EventInit` surface plus empty touch lists are modeled; the
    /// `Touch` interface itself stays absent, so list entries are empty arrays.
    pub(crate) fn dom_touch_event_constructor(
        &mut self,
        type_arg: Val<'gc>,
        init: Val<'gc>,
        new_target: Val<'gc>,
        construct: bool,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        if !construct {
            return Err(self.type_error("Constructor TouchEvent requires 'new'"));
        }
        let type_name = self.to_string(type_arg)?;
        let dictionary = self.dom_dictionary(init)?;
        let (bubbles, cancelable, composed) = self.dom_ui_flags(dictionary)?;
        let (_cell, event) = self.dom_ui_alloc(
            &type_name,
            bubbles,
            cancelable,
            composed,
            crate::native::DOM_TOUCH_EVENT_PROTO_ROOT,
        )?;
        crate::native::apply_new_target(self, event, new_target)
    }

    /// `new TransitionEvent(type, transitionEventInitDict)` (CSS Transitions
    /// Level 2 §4). The init dictionary extends `UIEventInit`: `view` and
    /// `detail` are consumed exactly as `UIEvent` consumes them.
    /// `propertyName` and `pseudoElement` default to the empty string;
    /// `elapsedTime` defaults to `0` seconds.
    pub(crate) fn dom_transition_event_constructor(
        &mut self,
        type_arg: Val<'gc>,
        init: Val<'gc>,
        new_target: Val<'gc>,
        construct: bool,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        if !construct {
            return Err(self.type_error("Constructor TransitionEvent requires 'new'"));
        }
        let type_name = self.to_string(type_arg)?;
        let dictionary = self.dom_dictionary(init)?;
        let (bubbles, cancelable, composed) = self.dom_ui_flags(dictionary)?;
        let has_dictionary = dictionary.is_some();
        let probe = dictionary.unwrap_or(Val::undef());
        let property_name = self.dom_ui_string(probe, has_dictionary, "propertyName", "")?;
        let elapsed_time = self.dom_ui_number(dictionary, "elapsedTime", 0.0)?;
        let pseudo_element = self.dom_ui_string(probe, has_dictionary, "pseudoElement", "")?;
        let view = if has_dictionary {
            let raw = self.get_str(probe, "view")?;
            if self.is_undefined(raw) {
                Val::null()
            } else {
                self.dom_ui_view(raw)?
            }
        } else {
            Val::null()
        };
        let detail = self.dom_ui_number(dictionary, "detail", 0.0)?;
        let (cell, event) = self.dom_ui_alloc(
            &type_name,
            bubbles,
            cancelable,
            composed,
            crate::native::DOM_TRANSITION_EVENT_PROTO_ROOT,
        )?;
        let property_value = self.new_string(&property_name)?;
        let pseudo_value = self.new_string(&pseudo_element)?;
        self.dom_ui_store(cell, H_TRANS_PROPERTY, property_value)?;
        self.dom_ui_store(cell, H_TRANS_ELAPSED, Val::number(elapsed_time))?;
        self.dom_ui_store(cell, H_TRANS_PSEUDO, pseudo_value)?;
        self.dom_ui_store(cell, H_VIEW, view)?;
        self.dom_ui_store(cell, H_DETAIL, Val::number(detail))?;
        crate::native::apply_new_target(self, event, new_target)
    }

    /// Reads a hidden member or answers `default` when storage is absent.
    fn dom_ui_or(
        &mut self,
        this: Val<'gc>,
        key: &str,
        default: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let value = self.dom_ui_load(this, key)?;
        if self.is_undefined(value) {
            return Ok(default);
        }
        Ok(value)
    }

    /// `UIEvent.view` (UI Events §5.2).
    pub(crate) fn dom_ui_view_value(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_ui_or(this, H_VIEW, Val::null())
    }

    /// `UIEvent.detail` (UI Events §5.2).
    pub(crate) fn dom_ui_detail_value(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_ui_or(this, H_DETAIL, Val::number(0.0))
    }

    /// `FocusEvent.relatedTarget` (UI Events §5.5).
    pub(crate) fn dom_focus_related_value(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_ui_or(this, H_RELATED, Val::null())
    }

    /// Generic numeric UI member.
    fn dom_ui_num(&mut self, this: Val<'gc>, key: &str) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_ui_or(this, key, Val::number(0.0))
    }

    /// Generic boolean UI member.
    fn dom_ui_flag(&mut self, this: Val<'gc>, key: &str) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_ui_or(this, key, Val::bool(false))
    }

    /// Generic string UI member.
    fn dom_ui_text(&mut self, this: Val<'gc>, key: &str) -> Result<Val<'gc>, Fail<'gc>> {
        let empty = self.new_string("")?;
        self.dom_ui_or(this, key, empty)
    }

    /// `MouseEvent.screenX` and siblings.
    pub(crate) fn dom_mouse_screen_x(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_ui_num(this, H_SCREEN_X)
    }

    /// `MouseEvent.screenY`.
    pub(crate) fn dom_mouse_screen_y(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_ui_num(this, H_SCREEN_Y)
    }

    /// `MouseEvent.clientX`.
    pub(crate) fn dom_mouse_client_x(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_ui_num(this, H_CLIENT_X)
    }

    /// `MouseEvent.clientY`.
    pub(crate) fn dom_mouse_client_y(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_ui_num(this, H_CLIENT_Y)
    }

    /// `MouseEvent.button`.
    pub(crate) fn dom_mouse_button(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_ui_num(this, H_BUTTON)
    }

    /// `MouseEvent.buttons`.
    pub(crate) fn dom_mouse_buttons(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_ui_num(this, H_BUTTONS)
    }

    /// `MouseEvent.relatedTarget`.
    pub(crate) fn dom_mouse_related(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_ui_or(this, H_RELATED, Val::null())
    }

    /// `EventModifierInit.ctrlKey`.
    pub(crate) fn dom_mod_ctrl(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_ui_flag(this, H_CTRL)
    }

    /// `EventModifierInit.shiftKey`.
    pub(crate) fn dom_mod_shift(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_ui_flag(this, H_SHIFT)
    }

    /// `EventModifierInit.altKey`.
    pub(crate) fn dom_mod_alt(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_ui_flag(this, H_ALT)
    }

    /// `EventModifierInit.metaKey`.
    pub(crate) fn dom_mod_meta(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_ui_flag(this, H_META)
    }

    /// `getModifierState(key)` (UI Events §5.2.2).
    pub(crate) fn dom_mod_get_state(
        &mut self,
        this: Val<'gc>,
        key: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        self.dom_event_cell(this)?;
        let name = self.to_string(key)?;
        let stored = match name.as_str() {
            "Control" => self.dom_ui_load(this, H_CTRL)?,
            "Shift" => self.dom_ui_load(this, H_SHIFT)?,
            "Alt" => self.dom_ui_load(this, H_ALT)?,
            "Meta" => self.dom_ui_load(this, H_META)?,
            _ => Val::bool(false),
        };
        if self.is_undefined(stored) {
            return Ok(Val::bool(false));
        }
        Ok(Val::bool(self.to_boolean(stored)?))
    }

    /// `KeyboardEvent.key`.
    pub(crate) fn dom_key_key(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_ui_text(this, H_KEY)
    }

    /// `KeyboardEvent.code`.
    pub(crate) fn dom_key_code_name(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_ui_text(this, H_CODE)
    }

    /// `KeyboardEvent.location`.
    pub(crate) fn dom_key_location(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_ui_num(this, H_LOCATION)
    }

    /// `KeyboardEvent.repeat`.
    pub(crate) fn dom_key_repeat(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_ui_flag(this, H_REPEAT)
    }

    /// `KeyboardEvent.isComposing`.
    pub(crate) fn dom_key_composing(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_ui_flag(this, H_COMPOSING)
    }

    /// `KeyboardEvent.keyCode` (legacy).
    pub(crate) fn dom_key_keycode(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_ui_num(this, H_KEYCODE)
    }

    /// `KeyboardEvent.charCode` (legacy).
    pub(crate) fn dom_key_charcode(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_ui_num(this, H_CHARCODE)
    }

    /// `KeyboardEvent.which` (legacy).
    pub(crate) fn dom_key_which(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_ui_num(this, H_WHICH)
    }

    /// `WheelEvent.deltaX`.
    pub(crate) fn dom_wheel_delta_x(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_ui_num(this, H_DELTAX)
    }

    /// `WheelEvent.deltaY`.
    pub(crate) fn dom_wheel_delta_y(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_ui_num(this, H_DELTAY)
    }

    /// `WheelEvent.deltaZ`.
    pub(crate) fn dom_wheel_delta_z(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_ui_num(this, H_DELTAZ)
    }

    /// `WheelEvent.deltaMode`.
    pub(crate) fn dom_wheel_delta_mode(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_ui_num(this, H_DELTAMODE)
    }

    /// `CompositionEvent.data`.
    pub(crate) fn dom_comp_data(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_ui_text(this, H_DATA)
    }

    /// `InputEvent.data` (nullable).
    pub(crate) fn dom_input_data(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_ui_or(this, H_DATA, Val::null())
    }

    /// `InputEvent.isComposing`.
    pub(crate) fn dom_input_composing(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_ui_flag(this, H_COMPOSING)
    }

    /// `InputEvent.inputType`.
    pub(crate) fn dom_input_type(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_ui_text(this, H_INPUT_TYPE)
    }

    /// `ErrorEvent.message`.
    pub(crate) fn dom_err_message(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_ui_text(this, H_MESSAGE)
    }

    /// `ErrorEvent.filename`.
    pub(crate) fn dom_err_filename(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_ui_text(this, H_FILENAME)
    }

    /// `ErrorEvent.lineno`.
    pub(crate) fn dom_err_lineno(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_ui_num(this, H_LINENO)
    }

    /// `ErrorEvent.colno`.
    pub(crate) fn dom_err_colno(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_ui_num(this, H_COLNO)
    }

    /// `ErrorEvent.error`.
    pub(crate) fn dom_err_error(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let value = self.dom_ui_load(this, H_ERROR)?;
        if self.is_undefined(value) {
            return Ok(Val::undef());
        }
        Ok(value)
    }

    /// `TransitionEvent.propertyName` (CSS Transitions Level 2 §4).
    pub(crate) fn dom_trans_property_name(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_ui_text(this, H_TRANS_PROPERTY)
    }

    /// `TransitionEvent.elapsedTime` in seconds (CSS Transitions Level 2 §4).
    pub(crate) fn dom_trans_elapsed_time(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_ui_num(this, H_TRANS_ELAPSED)
    }

    /// `TransitionEvent.pseudoElement` (CSS Transitions Level 2 §4).
    pub(crate) fn dom_trans_pseudo_element(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_ui_text(this, H_TRANS_PSEUDO)
    }

    /// `new AnimationEvent(type, animationEventInitDict)` (CSS Animations Level 1 §4.2).
    pub(crate) fn dom_animation_event_constructor(
        &mut self,
        type_arg: Val<'gc>,
        init: Val<'gc>,
        new_target: Val<'gc>,
        construct: bool,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        if !construct {
            return Err(self.type_error("Constructor AnimationEvent requires 'new'"));
        }
        let type_name = self.to_string(type_arg)?;
        let dictionary = self.dom_dictionary(init)?;
        let (bubbles, cancelable, composed) = self.dom_ui_flags(dictionary)?;
        let has_dictionary = dictionary.is_some();
        let probe = dictionary.unwrap_or(Val::undef());
        let animation_name = self.dom_ui_string(probe, has_dictionary, "animationName", "")?;
        let elapsed_time = self.dom_ui_number(dictionary, "elapsedTime", 0.0)?;
        let pseudo_element = self.dom_ui_string(probe, has_dictionary, "pseudoElement", "")?;
        let (cell, event) = self.dom_ui_alloc(
            &type_name,
            bubbles,
            cancelable,
            composed,
            DOM_ANIMATION_EVENT_PROTO_ROOT,
        )?;
        let anim_value = self.new_string(&animation_name)?;
        let pseudo_value = self.new_string(&pseudo_element)?;
        self.dom_ui_store(cell, "\0animName", anim_value)?;
        self.dom_ui_store(cell, H_TRANS_ELAPSED, Val::number(elapsed_time))?;
        self.dom_ui_store(cell, H_TRANS_PSEUDO, pseudo_value)?;
        apply_new_target(self, event, new_target)
    }

    pub(crate) fn dom_anim_animation_name(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_ui_text(this, "\0animName")
    }

    pub(crate) fn dom_anim_elapsed_time(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_ui_num(this, H_TRANS_ELAPSED)
    }

    pub(crate) fn dom_anim_pseudo_element(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_ui_text(this, H_TRANS_PSEUDO)
    }

    pub(crate) fn fire_animation_event_internal(
        &mut self,
        handle: u64,
        type_name: &str,
        animation_name: &str,
        elapsed_s: f64,
        pseudo_element: &str,
    ) -> Result<(), Fail<'gc>> {
        let path = self.dom_event_dispatch_keys(&handle.to_string(), type_name)?;
        let legacy = Self::legacy_webkit_event_type(type_name);
        let mut any_listener = false;
        for key in &path {
            if self.dom_target_has_any_listener_or_attr(key, type_name)? {
                any_listener = true;
                break;
            }
            if let Some(legacy_type) = legacy
                && self.dom_target_has_any_listener_or_attr(key, legacy_type)?
            {
                any_listener = true;
                break;
            }
        }
        if !any_listener {
            return Ok(());
        }
        let proto = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_ANIMATION_EVENT_PROTO_ROOT)
            .map_err(fail_gc)?;
        let time_stamp = self.dom_event_next_time_stamp()?;
        let cell = self.alloc_with(|token| {
            let mut object = JsCell::blank(KIND_DOM_EVENT);
            object.set_proto(token.field(proto));
            object.set_primitive_id(FLAG_INITIALIZED | FLAG_TRUSTED | FLAG_BUBBLES);
            object.assign_text(type_name);
            object.set_number(time_stamp);
            object
        })?;
        let event = Val::from_cell(cell);
        self.with_native_roots(|this| {
            let event_root = this.root_native(event);
            this.dom_event_attach_own_is_trusted(event_root.get(this))?;
            let anim_val = this.new_string(animation_name)?;
            let anim_root = this.root_native(anim_val);
            let pseudo_val = this.new_string(pseudo_element)?;
            let pseudo_root = this.root_native(pseudo_val);
            let elapsed = if elapsed_s.is_finite() {
                elapsed_s
            } else {
                0.0
            };
            if let Some(event_cell) = event_root.get(this).cell() {
                let anim = anim_root.get(this);
                this.dom_ui_store(event_cell, "\0animName", anim)?;
            }
            if let Some(event_cell) = event_root.get(this).cell() {
                this.dom_ui_store(event_cell, H_TRANS_ELAPSED, Val::number(elapsed))?;
            }
            if let Some(event_cell) = event_root.get(this).cell() {
                let pseudo = pseudo_root.get(this);
                this.dom_ui_store(event_cell, H_TRANS_PSEUDO, pseudo)?;
            }
            let event = event_root.get(this);
            this.dom_dispatch_path_host_trusted(event, &path)?;
            this.drain_microtasks()?;
            Ok(())
        })
    }

    pub(crate) fn flush_details_toggles_internal(&mut self) -> Result<usize, Fail<'gc>> {
        let toggles = self.dom_host_call(|host| host.drain_details_toggles())?;
        let count = toggles.len();
        for (handle, old_state, new_state) in toggles {
            let proto = self
                .scope
                .handle_from_named_root::<JsCell>(DOM_EVENT_PROTO_ROOT)
                .map_err(fail_gc)?;
            let time_stamp = self.dom_event_next_time_stamp()?;
            let cell = self.alloc_with(|token| {
                let mut object = JsCell::blank(KIND_DOM_EVENT);
                object.set_proto(token.field(proto));
                object.set_primitive_id(FLAG_INITIALIZED | FLAG_TRUSTED);
                object.assign_text("toggle");
                object.set_number(time_stamp);
                object
            })?;
            let event = Val::from_cell(cell);
            self.dom_event_attach_own_is_trusted(event)?;
            let old_v = self.new_string(&old_state)?;
            let new_v = self.new_string(&new_state)?;
            self.def_val(
                cell,
                &PKey::Str("oldState".into()),
                old_v,
                false,
                true,
                true,
            )?;
            self.def_val(
                cell,
                &PKey::Str("newState".into()),
                new_v,
                false,
                true,
                true,
            )?;
            let path = vec![handle.to_string()];
            self.dom_dispatch_path_host_trusted(event, &path)?;
            self.drain_microtasks()?;
        }
        Ok(count)
    }

    /// Fires trusted `readystatechange` (`"interactive"`), `DOMContentLoaded`,
    /// and `readystatechange` (`"complete"`) per WHATWG HTML §13.2.7.
    pub(crate) fn fire_dom_content_loaded_internal(&mut self) -> Result<(), Fail<'gc>> {
        let doc_handle = self.dom_primary_document_handle()?;
        let doc_key = doc_handle.to_string();

        // Step 1: transition current document readiness to "interactive" and
        // fire non-bubbling `readystatechange` at `document`.
        self.document_ready_state = "interactive";
        let proto = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_EVENT_PROTO_ROOT)
            .map_err(fail_gc)?;
        let ts_rs1 = self.dom_event_next_time_stamp()?;
        let rs1_cell = self.alloc_with(|token| {
            let mut object = JsCell::blank(KIND_DOM_EVENT);
            object.set_proto(token.field(proto));
            object.set_primitive_id(FLAG_INITIALIZED | FLAG_TRUSTED);
            object.assign_text("readystatechange");
            object.set_number(ts_rs1);
            object
        })?;
        let rs1 = Val::from_cell(rs1_cell);
        self.dom_event_attach_own_is_trusted(rs1)?;
        self.dom_dispatch_path_host_trusted(rs1, std::slice::from_ref(&doc_key))?;
        self.drain_microtasks()?;

        // Step 4: fire bubbling `DOMContentLoaded` at `document`.
        let proto = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_EVENT_PROTO_ROOT)
            .map_err(fail_gc)?;
        let ts1 = self.dom_event_next_time_stamp()?;
        let dcl_cell = self.alloc_with(|token| {
            let mut object = JsCell::blank(KIND_DOM_EVENT);
            object.set_proto(token.field(proto));
            object.set_primitive_id(FLAG_INITIALIZED | FLAG_TRUSTED | FLAG_BUBBLES);
            object.assign_text("DOMContentLoaded");
            object.set_number(ts1);
            object
        })?;
        let dcl = Val::from_cell(dcl_cell);
        self.dom_event_attach_own_is_trusted(dcl)?;
        let dcl_path = self.dom_event_dispatch_keys(&doc_key, "DOMContentLoaded")?;
        self.dom_dispatch_path_host_trusted(dcl, &dcl_path)?;
        self.drain_microtasks()?;

        // Step 7: transition current document readiness to "complete" and fire
        // non-bubbling `readystatechange` at `document`.
        self.document_ready_state = "complete";
        let proto = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_EVENT_PROTO_ROOT)
            .map_err(fail_gc)?;
        let ts_rs2 = self.dom_event_next_time_stamp()?;
        let rs2_cell = self.alloc_with(|token| {
            let mut object = JsCell::blank(KIND_DOM_EVENT);
            object.set_proto(token.field(proto));
            object.set_primitive_id(FLAG_INITIALIZED | FLAG_TRUSTED);
            object.assign_text("readystatechange");
            object.set_number(ts_rs2);
            object
        })?;
        let rs2 = Val::from_cell(rs2_cell);
        self.dom_event_attach_own_is_trusted(rs2)?;
        self.dom_dispatch_path_host_trusted(rs2, std::slice::from_ref(&doc_key))?;
        self.drain_microtasks()?;
        Ok(())
    }

    /// Fires trusted `load` at `window` (WHATWG HTML §13.2.7 step 8).
    pub(crate) fn fire_window_load_internal(&mut self) -> Result<(), Fail<'gc>> {
        // Step 8: fire `load` at `window`.
        let proto = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_EVENT_PROTO_ROOT)
            .map_err(fail_gc)?;
        let ts2 = self.dom_event_next_time_stamp()?;
        let load_cell = self.alloc_with(|token| {
            let mut object = JsCell::blank(KIND_DOM_EVENT);
            object.set_proto(token.field(proto));
            object.set_primitive_id(FLAG_INITIALIZED | FLAG_TRUSTED);
            object.assign_text("load");
            object.set_number(ts2);
            object
        })?;
        let load_ev = Val::from_cell(load_cell);
        self.dom_event_attach_own_is_trusted(load_ev)?;
        self.dom_dispatch_path_host_trusted(load_ev, &[WINDOW_TARGET_KEY.to_owned()])?;
        self.drain_microtasks()?;
        Ok(())
    }

    /// Fires trusted `readystatechange` (`"interactive"`), `DOMContentLoaded`,
    /// `readystatechange` (`"complete"`), and window `load` per WHATWG HTML §13.2.7.
    pub(crate) fn fire_dom_content_loaded_and_window_load_internal(
        &mut self,
    ) -> Result<(), Fail<'gc>> {
        self.fire_dom_content_loaded_internal()?;
        self.fire_window_load_internal()
    }

    /// Shared legacy-init guard: a no-op while the event is dispatching (WHATWG
    /// DOM §2.2), otherwise delegates to `update`.
    fn dom_ui_init_guard(
        &mut self,
        this: Val<'gc>,
        update: impl FnOnce(&mut Self, Gc<'gc, JsCell>) -> Result<(), Fail<'gc>>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.dom_event_cell(this)?;
        if self.dom_event_flag(cell, FLAG_DISPATCHING)? {
            return Ok(Val::undef());
        }
        update(self, cell)?;
        Ok(Val::undef())
    }

    /// `UIEvent.initUIEvent(type, bubbles, cancelable, view, detail)` (legacy).
    pub(crate) fn dom_ui_init_event(
        &mut self,
        this: Val<'gc>,
        type_arg: Val<'gc>,
        bubbles: Val<'gc>,
        cancelable: Val<'gc>,
        view: Val<'gc>,
        detail: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        let type_name = self.to_string(type_arg)?;
        let bubbles = self.to_boolean(bubbles)?;
        let cancelable = self.to_boolean(cancelable)?;
        let view = if arg_count < 4 || self.is_undefined(view) {
            Val::null()
        } else {
            self.dom_ui_view(view)?
        };
        let detail = if arg_count < 5 || self.is_undefined(detail) {
            0.0
        } else {
            self.to_number(detail)?
        };
        self.dom_ui_init_guard(this, |vm, cell| {
            vm.dom_event_initialize(cell, &type_name, bubbles, cancelable)?;
            vm.dom_ui_store(cell, H_VIEW, view)?;
            vm.dom_ui_store(cell, H_DETAIL, Val::number(detail))?;
            Ok(())
        })
    }

    /// `MouseEvent.initMouseEvent(...)` (legacy, 15 parameters).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn dom_mouse_init_event(
        &mut self,
        this: Val<'gc>,
        type_arg: Val<'gc>,
        bubbles: Val<'gc>,
        cancelable: Val<'gc>,
        view: Val<'gc>,
        detail: Val<'gc>,
        screen_x: Val<'gc>,
        screen_y: Val<'gc>,
        client_x: Val<'gc>,
        client_y: Val<'gc>,
        ctrl: Val<'gc>,
        alt: Val<'gc>,
        shift: Val<'gc>,
        meta: Val<'gc>,
        button: Val<'gc>,
        related: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        let type_name = self.to_string(type_arg)?;
        let bubbles = self.to_boolean(bubbles)?;
        let cancelable = self.to_boolean(cancelable)?;
        let view = if arg_count < 4 || self.is_undefined(view) {
            Val::null()
        } else {
            self.dom_ui_view(view)?
        };
        let number_or = |vm: &mut Self,
                         value: Val<'gc>,
                         count: usize,
                         index: usize|
         -> Result<f64, Fail<'gc>> {
            if arg_count < count || vm.is_undefined(value) {
                let _ = index;
                return Ok(0.0);
            }
            vm.to_number(value)
        };
        let flag_or = |vm: &mut Self, value: Val<'gc>, count: usize| -> Result<bool, Fail<'gc>> {
            if arg_count < count || vm.is_undefined(value) {
                return Ok(false);
            }
            vm.to_boolean(value)
        };
        let detail = number_or(self, detail, 5, 0)?;
        let screen_x = number_or(self, screen_x, 6, 0)?;
        let screen_y = number_or(self, screen_y, 7, 0)?;
        let client_x = number_or(self, client_x, 8, 0)?;
        let client_y = number_or(self, client_y, 9, 0)?;
        let ctrl = flag_or(self, ctrl, 10)?;
        let alt = flag_or(self, alt, 11)?;
        let shift = flag_or(self, shift, 12)?;
        let meta = flag_or(self, meta, 13)?;
        let button = number_or(self, button, 14, 0)?;
        let related = if arg_count < 16 || self.is_null(related) || self.is_undefined(related) {
            Val::null()
        } else {
            related
        };
        self.dom_ui_init_guard(this, |vm, cell| {
            vm.dom_event_initialize(cell, &type_name, bubbles, cancelable)?;
            vm.dom_ui_store(cell, H_VIEW, view)?;
            vm.dom_ui_store(cell, H_DETAIL, Val::number(detail))?;
            vm.dom_ui_store(cell, H_SCREEN_X, Val::number(screen_x))?;
            vm.dom_ui_store(cell, H_SCREEN_Y, Val::number(screen_y))?;
            vm.dom_ui_store(cell, H_CLIENT_X, Val::number(client_x))?;
            vm.dom_ui_store(cell, H_CLIENT_Y, Val::number(client_y))?;
            vm.dom_ui_store(cell, H_CTRL, Val::bool(ctrl))?;
            vm.dom_ui_store(cell, H_ALT, Val::bool(alt))?;
            vm.dom_ui_store(cell, H_SHIFT, Val::bool(shift))?;
            vm.dom_ui_store(cell, H_META, Val::bool(meta))?;
            vm.dom_ui_store(cell, H_BUTTON, Val::number(button))?;
            vm.dom_ui_store(cell, H_BUTTONS, Val::number(0.0))?;
            vm.dom_ui_store(cell, H_RELATED, related)?;
            Ok(())
        })
    }

    /// `KeyboardEvent.initKeyboardEvent(...)` (legacy, WebKit nine-argument form
    /// plus the modern key/location tail). Only the dispatch guard is
    /// observable in `init-while-dispatching`; otherwise positional arguments
    /// update the most common members.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn dom_keyboard_init_event(
        &mut self,
        this: Val<'gc>,
        type_arg: Val<'gc>,
        bubbles: Val<'gc>,
        cancelable: Val<'gc>,
        view: Val<'gc>,
        key: Val<'gc>,
        location: Val<'gc>,
        modifiers: Val<'gc>,
        repeat: Val<'gc>,
        locale: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        let type_name = self.to_string(type_arg)?;
        let bubbles = self.to_boolean(bubbles)?;
        let cancelable = self.to_boolean(cancelable)?;
        let view = if arg_count < 4 || self.is_undefined(view) {
            Val::null()
        } else {
            self.dom_ui_view(view)?
        };
        let key = if arg_count < 5 || self.is_undefined(key) {
            None
        } else {
            Some(self.to_string(key)?)
        };
        let location = if arg_count < 6 || self.is_undefined(location) {
            None
        } else {
            Some(self.to_number(location)?)
        };
        let repeat = if arg_count < 9 || self.is_undefined(repeat) {
            None
        } else {
            Some(self.to_boolean(repeat)?)
        };
        let modifiers = if arg_count < 7 || self.is_undefined(modifiers) {
            None
        } else {
            Some(self.to_string(modifiers)?)
        };
        let locale = if arg_count < 10 || self.is_undefined(locale) {
            None
        } else {
            Some(self.to_string(locale)?)
        };
        let _ = locale;
        self.dom_ui_init_guard(this, |vm, cell| {
            vm.dom_event_initialize(cell, &type_name, bubbles, cancelable)?;
            vm.dom_ui_store(cell, H_VIEW, view)?;
            if let Some(key) = key.clone() {
                let value = vm.new_string(&key)?;
                vm.dom_ui_store(cell, H_KEY, value)?;
            }
            if let Some(location) = location {
                vm.dom_ui_store(cell, H_LOCATION, Val::number(location))?;
            }
            if let Some(repeat) = repeat {
                vm.dom_ui_store(cell, H_REPEAT, Val::bool(repeat))?;
            }
            if let Some(modifiers) = modifiers.clone() {
                let lower = modifiers.to_ascii_lowercase();
                let has = |name: &str| lower.contains(name);
                vm.dom_ui_store(cell, H_CTRL, Val::bool(has("ctrl")))?;
                vm.dom_ui_store(cell, H_SHIFT, Val::bool(has("shift")))?;
                vm.dom_ui_store(cell, H_ALT, Val::bool(has("alt")))?;
                vm.dom_ui_store(cell, H_META, Val::bool(has("meta")))?;
            }
            Ok(())
        })
    }

    /// `FocusEvent.initFocusEvent(type, bubbles, cancelable, view, detail,
    /// relatedTarget)` (legacy).
    pub(crate) fn dom_focus_init_event(
        &mut self,
        this: Val<'gc>,
        type_arg: Val<'gc>,
        bubbles: Val<'gc>,
        cancelable: Val<'gc>,
        view: Val<'gc>,
        detail: Val<'gc>,
        related: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        let type_name = self.to_string(type_arg)?;
        let bubbles = self.to_boolean(bubbles)?;
        let cancelable = self.to_boolean(cancelable)?;
        let view = if arg_count < 4 || self.is_undefined(view) {
            Val::null()
        } else {
            self.dom_ui_view(view)?
        };
        let detail = if arg_count < 5 || self.is_undefined(detail) {
            0.0
        } else {
            self.to_number(detail)?
        };
        let related = if arg_count < 6 || self.is_null(related) || self.is_undefined(related) {
            Val::null()
        } else {
            related
        };
        self.dom_ui_init_guard(this, |vm, cell| {
            vm.dom_event_initialize(cell, &type_name, bubbles, cancelable)?;
            vm.dom_ui_store(cell, H_VIEW, view)?;
            vm.dom_ui_store(cell, H_DETAIL, Val::number(detail))?;
            vm.dom_ui_store(cell, H_RELATED, related)?;
            Ok(())
        })
    }

    /// `CompositionEvent.initCompositionEvent(type, bubbles, cancelable, view,
    /// data)` (legacy).
    pub(crate) fn dom_composition_init_event(
        &mut self,
        this: Val<'gc>,
        type_arg: Val<'gc>,
        bubbles: Val<'gc>,
        cancelable: Val<'gc>,
        view: Val<'gc>,
        data: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        let type_name = self.to_string(type_arg)?;
        let bubbles = self.to_boolean(bubbles)?;
        let cancelable = self.to_boolean(cancelable)?;
        let view = if arg_count < 4 || self.is_undefined(view) {
            Val::null()
        } else {
            self.dom_ui_view(view)?
        };
        let data = if arg_count < 5 || self.is_undefined(data) {
            String::new()
        } else {
            self.to_string(data)?
        };
        self.dom_ui_init_guard(this, |vm, cell| {
            vm.dom_event_initialize(cell, &type_name, bubbles, cancelable)?;
            vm.dom_ui_store(cell, H_VIEW, view)?;
            let value = vm.new_string(&data)?;
            vm.dom_ui_store(cell, H_DATA, value)?;
            Ok(())
        })
    }

    /// `TextEvent.initTextEvent(type, bubbles, cancelable, view, data)`
    /// (legacy UI Events §5.8). Spec: the default `data` value in the IDL is the
    /// string "undefined"; otherwise the initializer matches `initUIEvent`.
    pub(crate) fn dom_text_init_event(
        &mut self,
        this: Val<'gc>,
        type_arg: Val<'gc>,
        bubbles: Val<'gc>,
        cancelable: Val<'gc>,
        view: Val<'gc>,
        data: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        let type_name = self.to_string(type_arg)?;
        let bubbles = self.to_boolean(bubbles)?;
        let cancelable = self.to_boolean(cancelable)?;
        let view = if arg_count < 4 || self.is_undefined(view) {
            Val::null()
        } else {
            self.dom_ui_view(view)?
        };
        let data = if arg_count < 5 || self.is_undefined(data) {
            "undefined".to_owned()
        } else {
            self.to_string(data)?
        };
        self.dom_ui_init_guard(this, |vm, cell| {
            vm.dom_event_initialize(cell, &type_name, bubbles, cancelable)?;
            vm.dom_ui_store(cell, H_VIEW, view)?;
            let value = vm.new_string(&data)?;
            vm.dom_ui_store(cell, H_DATA, value)?;
            Ok(())
        })
    }

    /// Fires one host-generated `MouseEvent` at the DOM node identified by
    /// `handle`, returning whether the event's default action may proceed
    /// (`!defaultPrevented`).
    ///
    /// Spec: UI Events §3.2/§5.3 and WHATWG DOM §2.9. The event is trusted
    /// (host dispatch, not `dispatchEvent`), bubbles, is cancelable and
    /// composed, and carries the host's client coordinates, button, and
    /// button state. Running the activation behavior — following a link,
    /// toggling a checkbox, submitting a form — is the embedder's job
    /// (WHATWG HTML §6.5); this only dispatches and reports the verdict.
    /// Non-finite coordinates are reported as 0 rather than leaking `NaN`.
    pub(crate) fn fire_host_mouse_event(
        &mut self,
        handle: u64,
        kind: HostMouseEvent,
        client_x: f64,
        client_y: f64,
        button: u16,
    ) -> Result<bool, Fail<'gc>> {
        let type_name = kind.type_name();
        let (cell, event) = self.dom_ui_alloc(
            type_name,
            true,
            true,
            true,
            crate::native::DOM_MOUSE_EVENT_PROTO_ROOT,
        )?;
        // Host dispatch is trusted (WHATWG DOM §2.9); `dom_ui_alloc` only sets
        // the init-dictionary flags, so the bit is set here exactly as
        // `fire_element_load` does.
        let flags = self.dom_event_flags(cell)? | FLAG_TRUSTED;
        self.dom_event_set_flags(cell, flags)?;
        let client_x = if client_x.is_finite() { client_x } else { 0.0 };
        let client_y = if client_y.is_finite() { client_y } else { 0.0 };
        // No screen mapping exists in this tier: screen coordinates repeat the
        // client coordinates rather than pretending to know the window origin.
        self.dom_ui_store(cell, H_VIEW, Val::null())?;
        self.dom_ui_store(cell, H_DETAIL, Val::number(kind.detail()))?;
        self.dom_ui_store(cell, H_SCREEN_X, Val::number(client_x))?;
        self.dom_ui_store(cell, H_SCREEN_Y, Val::number(client_y))?;
        self.dom_ui_store(cell, H_CLIENT_X, Val::number(client_x))?;
        self.dom_ui_store(cell, H_CLIENT_Y, Val::number(client_y))?;
        self.dom_ui_store(cell, H_BUTTON, Val::number(f64::from(button)))?;
        self.dom_ui_store(cell, H_BUTTONS, Val::number(kind.buttons()))?;
        self.dom_ui_store(cell, H_CTRL, Val::bool(false))?;
        self.dom_ui_store(cell, H_SHIFT, Val::bool(false))?;
        self.dom_ui_store(cell, H_ALT, Val::bool(false))?;
        self.dom_ui_store(cell, H_META, Val::bool(false))?;
        self.dom_ui_store(cell, H_RELATED, Val::null())?;
        let path = self.dom_event_dispatch_keys(&handle.to_string(), type_name)?;
        let verdict = self.dom_dispatch_path_host_trusted(event, &path)?;
        let allowed = self.as_bool(verdict).unwrap_or(false);
        self.drain_microtasks()?;
        Ok(allowed)
    }

    /// Fires a non-bubbling, non-cancelable `load` event on the DOM element at `handle`
    /// (WHATWG HTML §4.8.5 and §4.8.7).
    pub(crate) fn fire_element_load(&mut self, handle: u64) -> Result<(), Fail<'gc>> {
        self.fire_element_simple_event(handle, "load")
    }

    /// Fires a non-bubbling, non-cancelable `error` event on the DOM element at `handle`
    /// (WHATWG HTML §4.12.1).
    pub(crate) fn fire_element_error(&mut self, handle: u64) -> Result<(), Fail<'gc>> {
        self.fire_element_simple_event(handle, "error")
    }

    pub(crate) fn fire_element_simple_event(
        &mut self,
        handle: u64,
        type_name: &str,
    ) -> Result<(), Fail<'gc>> {
        self.fire_element_simple_event_with_timing(handle, type_name, None)
    }

    /// Fires a trusted SMIL timing event (`beginEvent`, `endEvent`,
    /// `repeatEvent`) carrying the TimeEvent iteration `detail` and the
    /// elapsed animation time in seconds.
    ///
    /// `detail` matches SVG TimeEvent (0 for begin/end, 1-based repeat
    /// iteration). `elapsedTime` is an Aux Engine extension on the event (SVG
    /// Animations Level 2 TimeEvent itself defines only `view` and `detail`);
    /// it reports animation-local elapsed seconds and is kept by the SMIL
    /// timing-event contract tests.
    pub(crate) fn fire_element_svg_timing_event(
        &mut self,
        handle: u64,
        type_name: &str,
        detail: f64,
        elapsed_s: f64,
    ) -> Result<(), Fail<'gc>> {
        self.fire_element_simple_event_with_timing(handle, type_name, Some((detail, elapsed_s)))
    }

    fn fire_element_simple_event_with_timing(
        &mut self,
        handle: u64,
        type_name: &str,
        timing: Option<(f64, f64)>,
    ) -> Result<(), Fail<'gc>> {
        self.with_native_roots(|vm| {
            let proto = vm
                .scope
                .handle_from_named_root::<JsCell>(DOM_EVENT_PROTO_ROOT)
                .map_err(fail_gc)?;
            let time_stamp = vm.dom_event_next_time_stamp()?;
            let cell = vm.alloc_with(|token| {
                let mut object = JsCell::blank(KIND_DOM_EVENT);
                object.set_proto(token.field(proto));
                object.set_primitive_id(FLAG_INITIALIZED | FLAG_TRUSTED);
                object.assign_text(type_name);
                object.set_number(time_stamp);
                object
            })?;
            let event_root = vm.root_native(Val::from_cell(cell));
            vm.dom_event_attach_own_is_trusted(event_root.get(vm))?;
            if let Some((detail, elapsed_s)) = timing
                && let Some(ev_cell) = event_root.get(vm).cell()
            {
                let elapsed_s = if elapsed_s.is_finite() {
                    elapsed_s
                } else {
                    0.0
                };
                vm.def_val(
                    ev_cell,
                    &PKey::Str("detail".into()),
                    Val::number(detail),
                    false,
                    false,
                    true,
                )?;
                vm.def_val(
                    ev_cell,
                    &PKey::Str("elapsedTime".into()),
                    Val::number(elapsed_s),
                    false,
                    false,
                    true,
                )?;
            }
            // The IDL `on<type>` slot runs here unless the element carries an
            // `on<type>` content attribute: that attribute is compiled and invoked
            // by the dispatch's AT_TARGET bubble step below, and a body/frameset
            // attribute forwards to the same window slot, so running both would
            // invoke one handler twice.
            let handler_attr = format!("on{type_name}");
            let handle_key = handle.to_string();
            if !vm.dom_event_handler_attribute_present(handle, &handler_attr)?
                && !vm.dom_has_active_idl_handler(&handle_key, type_name)?
            {
                let target = vm.dom_wrap(handle)?;
                let target_root = vm.root_native(target);
                let on_handler = vm.get_str(target_root.get(vm), &handler_attr)?;
                let on_handler_root = vm.root_native(on_handler);
                if vm.is_callable(on_handler_root.get(vm))? {
                    if let Some(ev_cell) = event_root.get(vm).cell() {
                        vm.dom_event_set_target_key(ev_cell, 0, Some(&handle_key))?;
                        vm.dom_event_set_target_key(ev_cell, 1, Some(&handle_key))?;
                        vm.dom_event_set_phase(ev_cell, PHASE_AT_TARGET)?;
                    }
                    let call_res = vm.call_value(
                        on_handler_root.get(vm),
                        target_root.get(vm),
                        &[event_root.get(vm)],
                        CallMode::Call,
                    );
                    if let Some(ev_cell) = event_root.get(vm).cell() {
                        vm.dom_event_set_target_key(ev_cell, 1, None)?;
                        vm.dom_event_set_phase(ev_cell, 0)?;
                    }
                    call_res?;
                }
            }
            let path = vec![handle_key];
            vm.dom_dispatch_path_host_trusted(event_root.get(vm), &path)?;
            vm.drain_microtasks()?;
            Ok(())
        })
    }

    /// Fires a trusted `transitionend` event at the DOM node identified by
    /// `handle` (CSS Transitions Level 2 §4). The event bubbles and is
    /// composed but not cancelable, as the transition event kinds are; the
    /// `ontransitionend` IDL property runs at the target before the listener
    /// path unless the element carries an `ontransitionend` content attribute,
    /// which the dispatch's AT_TARGET bubble step compiles and runs instead.
    pub(crate) fn fire_transition_end_event(
        &mut self,
        handle: u64,
        property: &str,
        elapsed_s: f64,
        pseudo_element: &str,
    ) -> Result<(), Fail<'gc>> {
        self.fire_transition_event_internal(
            handle,
            "transitionend",
            property,
            elapsed_s,
            pseudo_element,
        )
    }

    pub(crate) fn fire_transition_event_internal(
        &mut self,
        handle: u64,
        type_name: &str,
        property: &str,
        elapsed_s: f64,
        pseudo_element: &str,
    ) -> Result<(), Fail<'gc>> {
        let proto = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_TRANSITION_EVENT_PROTO_ROOT)
            .map_err(fail_gc)?;
        let time_stamp = self.dom_event_next_time_stamp()?;
        let cell = self.alloc_with(|token| {
            let mut object = JsCell::blank(KIND_DOM_EVENT);
            object.set_proto(token.field(proto));
            object.set_primitive_id(FLAG_INITIALIZED | FLAG_TRUSTED | FLAG_BUBBLES | FLAG_COMPOSED);
            object.assign_text(type_name);
            object.set_number(time_stamp);
            object
        })?;
        let event = Val::from_cell(cell);
        self.dom_event_attach_own_is_trusted(event)?;
        let property_value = self.new_string(property)?;
        let pseudo_value = self.new_string(pseudo_element)?;
        self.dom_ui_store(cell, H_TRANS_PROPERTY, property_value)?;
        let elapsed = if elapsed_s.is_finite() {
            elapsed_s
        } else {
            0.0
        };
        self.dom_ui_store(cell, H_TRANS_ELAPSED, Val::number(elapsed))?;
        self.dom_ui_store(cell, H_TRANS_PSEUDO, pseudo_value)?;
        // See `fire_element_load`: a content attribute, when present, owns the
        // handler and the dispatch step runs it.
        let handler_attr = format!("on{type_name}");
        if !self.dom_event_handler_attribute_present(handle, &handler_attr)?
            && !self.dom_has_active_idl_handler(&handle.to_string(), type_name)?
        {
            let target = self.dom_wrap(handle)?;
            let on_handler = self.get_str(target, &handler_attr)?;
            if self.is_callable(on_handler)? {
                self.dom_event_set_target_key(cell, 0, Some(&handle.to_string()))?;
                self.dom_event_set_target_key(cell, 1, Some(&handle.to_string()))?;
                self.dom_event_set_phase(cell, PHASE_AT_TARGET)?;
                let call_res = self.call_value(on_handler, target, &[event], CallMode::Call);
                self.dom_event_set_target_key(cell, 1, None)?;
                self.dom_event_set_phase(cell, 0)?;
                call_res?;
            }
        }
        let path = self.dom_event_dispatch_keys_composed(&handle.to_string(), type_name, true)?;
        self.dom_dispatch_path_host_trusted(event, &path)?;
        self.drain_microtasks()?;
        Ok(())
    }
}

impl HostMouseEvent {
    /// The DOM event type this kind fires.
    #[must_use]
    pub const fn type_name(self) -> &'static str {
        match self {
            Self::Down => "mousedown",
            Self::Up => "mouseup",
            Self::Click => "click",
        }
    }

    /// `MouseEvent.buttons` while this event fires (UI Events §5.3): the
    /// primary button is held during `mousedown` and released by `mouseup`
    /// and `click`.
    #[must_use]
    pub const fn buttons(self) -> f64 {
        match self {
            Self::Down => 1.0,
            Self::Up | Self::Click => 0.0,
        }
    }

    /// `MouseEvent.detail`: `mousedown`/`mouseup` report 0, `click` the
    /// current click count, which a single host click reports as 1.
    #[must_use]
    pub const fn detail(self) -> f64 {
        match self {
            Self::Down | Self::Up => 0.0,
            Self::Click => 1.0,
        }
    }
}
