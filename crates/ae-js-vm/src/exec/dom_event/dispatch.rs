use super::*;

/// Whether `type_name` is a CSS Animations Level 1 §4.2 lifecycle event
/// (including legacy `webkitAnimation*` aliases).
pub(crate) fn is_animation_event_type(type_name: &str) -> bool {
    matches!(
        type_name,
        "animationstart"
            | "animationiteration"
            | "animationend"
            | "animationcancel"
            | "webkitAnimationStart"
            | "webkitAnimationIteration"
            | "webkitAnimationEnd"
    )
}

impl<'gc> Interp<'gc> {
    /// The receiver as a DOM event cell, with the Web IDL brand check.
    pub(in crate::exec) fn dom_event_cell(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.kind(cell)? != KIND_DOM_EVENT {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(cell)
    }

    /// The `Event` argument, with the Web IDL typed-argument message.
    pub(super) fn dom_event_argument(
        &mut self,
        value: Val<'gc>,
    ) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let Some(cell) = value.cell else {
            return Err(self.type_error("parameter is not of type 'Event'"));
        };
        if self.kind(cell)? != KIND_DOM_EVENT {
            return Err(self.type_error("parameter is not of type 'Event'"));
        }
        Ok(cell)
    }

    /// Marks `event`, which the user agent made, as trusted (WHATWG DOM §2.2).
    pub(crate) fn dom_event_trust(&mut self, event: Val<'gc>) -> Result<(), Fail<'gc>> {
        let Some(cell) = event.cell else {
            return Err(super::host("event is not an object"));
        };
        let flags = self.dom_event_flags(cell)? | FLAG_TRUSTED;
        self.dom_event_set_flags(cell, flags)
    }

    pub(super) fn dom_event_flags(&mut self, cell: Gc<'gc, JsCell>) -> Result<u32, Fail<'gc>> {
        Ok(self.scope.get(cell).map_err(fail_gc)?.primitive_id())
    }

    pub(super) fn dom_event_set_flags(
        &mut self,
        cell: Gc<'gc, JsCell>,
        flags: u32,
    ) -> Result<(), Fail<'gc>> {
        self.scope
            .mutate_cell_payload(cell, |object| object.set_primitive_id(flags))
            .map_err(fail_gc)
    }

    pub(in crate::exec) fn dom_event_flag(
        &mut self,
        cell: Gc<'gc, JsCell>,
        flag: u32,
    ) -> Result<bool, Fail<'gc>> {
        Ok(self.dom_event_flags(cell)? & flag != 0)
    }

    pub(super) fn dom_event_set_flag(
        &mut self,
        cell: Gc<'gc, JsCell>,
        flag: u32,
        on: bool,
    ) -> Result<(), Fail<'gc>> {
        let mut flags = self.dom_event_flags(cell)?;
        if on {
            flags |= flag;
        } else {
            flags &= !flag;
        }
        self.dom_event_set_flags(cell, flags)
    }

    /// `eventPhase` currently stored on the event.
    fn dom_event_phase(&mut self, cell: Gc<'gc, JsCell>) -> Result<u32, Fail<'gc>> {
        Ok((self.dom_event_flags(cell)? & PHASE_MASK) >> PHASE_SHIFT)
    }

    pub(super) fn dom_event_set_phase(
        &mut self,
        cell: Gc<'gc, JsCell>,
        phase: u32,
    ) -> Result<(), Fail<'gc>> {
        let mut flags = self.dom_event_flags(cell)?;
        flags &= !PHASE_MASK;
        flags |= (phase & 3) << PHASE_SHIFT;
        self.dom_event_set_flags(cell, flags)
    }

    /// `target` (slot 0) or `currentTarget` (slot 1) as a dispatch key.
    ///
    /// A key is the empty string while the slot is unset, a decimal host handle
    /// for a node, or [`WINDOW_TARGET_KEY`] for the realm global.
    fn dom_event_target_key(
        &mut self,
        cell: Gc<'gc, JsCell>,
        slot: usize,
    ) -> Result<String, Fail<'gc>> {
        Ok(self
            .scope
            .get(cell)
            .map_err(fail_gc)?
            .keys_slice()
            .get(slot)
            .cloned()
            .unwrap_or_default())
    }

    pub(super) fn dom_event_set_target_key(
        &mut self,
        cell: Gc<'gc, JsCell>,
        slot: usize,
        key: Option<&str>,
    ) -> Result<(), Fail<'gc>> {
        self.scope
            .mutate_cell(cell, |object, _| {
                let keys = object.extra_mut().keys_mut();
                while keys.len() <= slot {
                    keys.push(String::new());
                }
                if let Some(text) = keys.get_mut(slot) {
                    text.clear();
                    if let Some(key) = key {
                        text.push_str(key);
                    }
                }
            })
            .map_err(fail_gc)
    }

    /// Resolves a stored dispatch key to the object it denotes.
    fn dom_event_target_value(&mut self, key: &str) -> Result<Option<Val<'gc>>, Fail<'gc>> {
        self.dom_event_key_value(key)
    }

    /// `CustomEvent.detail`; `undefined` for a plain `Event`.
    pub(super) fn dom_event_detail(
        &mut self,
        cell: Gc<'gc, JsCell>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let imm = self.scope.get(cell).map_err(fail_gc)?.promise_result_imm();
        match self
            .scope
            .read_field(cell, JsCell::promise_result_field)
            .map_err(fail_gc)?
        {
            Some(detail) => Ok(Val::from_cell(detail)),
            None => Ok(Val::bits(imm)),
        }
    }

    pub(crate) fn dom_event_set_detail(
        &mut self,
        cell: Gc<'gc, JsCell>,
        detail: Val<'gc>,
    ) -> Result<(), Fail<'gc>> {
        self.scope
            .mutate_cell(cell, |object, token| {
                write_slot(token, object.extra_mut().promise_result_mut(), detail);
            })
            .map_err(fail_gc)
    }

    /// `Event(type, eventInitDict)` / `CustomEvent(type, customEventInitDict)`.
    ///
    /// Spec: WHATWG DOM §2.2 (`Event` constructor) and §2.4 (`CustomEvent`
    /// constructor). Calling either constructor without `new` is a `TypeError`;
    /// an empty type is a valid `DOMString`.
    pub(crate) fn dom_event_constructor(
        &mut self,
        type_arg: Val<'gc>,
        init: Val<'gc>,
        new_target: Val<'gc>,
        construct: bool,
        custom: bool,
        message: bool,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let name = if custom {
            "CustomEvent"
        } else if message {
            "MessageEvent"
        } else {
            "Event"
        };
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        if !construct {
            return Err(self.type_error(&format!("Constructor {name} requires 'new'")));
        }
        let type_name = self.to_string(type_arg)?;
        let dictionary = self.dom_dictionary(init)?;
        let (bubbles, cancelable, composed) = match dictionary {
            Some(dictionary) => (
                self.dom_dictionary_bool(dictionary, "bubbles")?,
                self.dom_dictionary_bool(dictionary, "cancelable")?,
                self.dom_dictionary_bool(dictionary, "composed")?,
            ),
            None => (false, false, false),
        };
        // Spec: WHATWG DOM §2.4 (`CustomEvent.detail`) and WHATWG HTML §7.3.2
        // (`MessageEvent.data`) share the hidden value slot.
        let detail = if custom || message {
            let member = if message { "data" } else { "detail" };
            match dictionary {
                Some(dictionary) => {
                    let value = self.get_str(dictionary, member)?;
                    if self.is_undefined(value) {
                        Val::null()
                    } else {
                        value
                    }
                }
                None => Val::null(),
            }
        } else {
            Val::undef()
        };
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
        let proto_root = if custom {
            DOM_CUSTOM_EVENT_PROTO_ROOT
        } else {
            DOM_EVENT_PROTO_ROOT
        };
        let proto = self
            .scope
            .handle_from_named_root::<JsCell>(proto_root)
            .map_err(fail_gc)?;
        let time_stamp = self.dom_event_next_time_stamp()?;
        let cell = self.alloc_with(|token| {
            let mut object = JsCell::blank(KIND_DOM_EVENT);
            object.set_proto(token.field(proto));
            object.set_primitive_id(flags);
            object.set_text(type_name);
            object.set_number(time_stamp);
            object
        })?;
        let event = Val::from_cell(cell);
        self.dom_event_attach_own_is_trusted(event)?;
        if custom || message {
            self.dom_event_set_detail(cell, detail)?;
        }
        apply_new_target(self, event, new_target)
    }

    /// The next deterministic event timestamp.
    ///
    /// This tier has no wall clock, so the realm exposes a monotonic virtual
    /// millisecond counter: every constructed event gets a strictly larger
    /// `timeStamp`, which is what `Event-constructors` requires while staying
    /// reproducible across runs.
    pub(in crate::exec) fn dom_event_next_time_stamp(&mut self) -> Result<f64, Fail<'gc>> {
        Ok((self.performance.now_ms() * 200.0).floor() / 200.0)
    }

    /// Gives one event its own `isTrusted` accessor.
    ///
    /// Spec: WHATWG DOM §2.2 `[LegacyUnforgeable] readonly attribute boolean
    /// isTrusted`. The getter is the same function object as the one on
    /// `Event.prototype`, so two events report identical descriptors.
    pub(crate) fn dom_event_attach_own_is_trusted(
        &mut self,
        event: Val<'gc>,
    ) -> Result<(), Fail<'gc>> {
        let cache = self.dom_cache_value()?;
        let getter = self.get_str(cache, "event.isTrusted.getter")?;
        if getter.cell.is_none() {
            return Err(host("Event prototype lost the isTrusted getter"));
        }
        self.def_accessor_with_configurable(
            event,
            &PKey::Str("isTrusted".into()),
            Some(getter),
            None,
            true,
            false,
        )
    }

    pub(in crate::exec) fn dom_dictionary(
        &mut self,
        value: Val<'gc>,
    ) -> Result<Option<Val<'gc>>, Fail<'gc>> {
        if self.is_nullish(value) {
            return Ok(None);
        }
        if self.is_object(value)? {
            return Ok(Some(value));
        }
        Err(self.type_error("The event init argument is not an object"))
    }

    pub(super) fn dom_dictionary_bool(
        &mut self,
        dictionary: Val<'gc>,
        name: &str,
    ) -> Result<bool, Fail<'gc>> {
        let value = self.get_str(dictionary, name)?;
        self.to_boolean(value)
    }

    /// `Event.initEvent(type, bubbles, cancelable)` (legacy).
    ///
    /// Spec: WHATWG DOM §2.2. A no-op while the event is being dispatched, so
    /// a listener cannot re-initialize the running event; otherwise the whole
    /// event state returns to the initialized defaults.
    pub(crate) fn dom_event_init_event(
        &mut self,
        this: Val<'gc>,
        type_arg: Val<'gc>,
        bubbles: Val<'gc>,
        cancelable: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        let cell = self.dom_event_cell(this)?;
        let type_name = self.to_string(type_arg)?;
        let bubbles = self.to_boolean(bubbles)?;
        let cancelable = self.to_boolean(cancelable)?;
        if self.dom_event_flag(cell, FLAG_DISPATCHING)? {
            return Ok(Val::undef());
        }
        self.dom_event_initialize(cell, &type_name, bubbles, cancelable)?;
        Ok(Val::undef())
    }

    /// `CustomEvent.initCustomEvent(type, bubbles, cancelable, detail)`.
    ///
    /// Spec: WHATWG DOM §2.4. Same dispatch guard as `initEvent`, plus the
    /// `detail` slot; an omitted `detail` defaults to `null`.
    pub(crate) fn dom_event_init_custom_event(
        &mut self,
        this: Val<'gc>,
        type_arg: Val<'gc>,
        bubbles: Val<'gc>,
        cancelable: Val<'gc>,
        detail: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        let cell = self.dom_event_cell(this)?;
        let type_name = self.to_string(type_arg)?;
        let bubbles = self.to_boolean(bubbles)?;
        let cancelable = self.to_boolean(cancelable)?;
        if self.dom_event_flag(cell, FLAG_DISPATCHING)? {
            return Ok(Val::undef());
        }
        self.dom_event_initialize(cell, &type_name, bubbles, cancelable)?;
        let detail = if arg_count < 4 { Val::null() } else { detail };
        self.dom_event_set_detail(cell, detail)?;
        Ok(Val::undef())
    }

    /// The "initialize event" steps (WHATWG DOM §2.2).
    ///
    /// Unsets stop propagation, stop immediate propagation, and the canceled
    /// flag; sets `isTrusted` false; clears `target`; and stores the new type,
    /// `bubbles`, and `cancelable` values.
    pub(in crate::exec) fn dom_event_initialize(
        &mut self,
        cell: Gc<'gc, JsCell>,
        type_name: &str,
        bubbles: bool,
        cancelable: bool,
    ) -> Result<(), Fail<'gc>> {
        let mut flags = self.dom_event_flags(cell)?;
        flags &= !(FLAG_STOP | FLAG_STOP_IMMEDIATE | FLAG_DEFAULT_PREVENTED | FLAG_TRUSTED);
        flags &= !PHASE_MASK;
        flags |= FLAG_INITIALIZED;
        if bubbles {
            flags |= FLAG_BUBBLES;
        } else {
            flags &= !FLAG_BUBBLES;
        }
        if cancelable {
            flags |= FLAG_CANCELABLE;
        } else {
            flags &= !FLAG_CANCELABLE;
        }
        self.dom_event_set_flags(cell, flags)?;
        self.scope
            .mutate_cell_payload(cell, |object| object.assign_text(type_name))
            .map_err(fail_gc)?;
        self.dom_event_set_target_key(cell, 0, None)
    }

    pub(crate) fn dom_event_prevent_default(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.dom_event_cell(this)?;
        // Spec: WHATWG DOM §2.9, set the canceled flag. A passive listener's
        // `preventDefault` is a no-op, as is a non-cancelable event's.
        if self.dom_event_flag(cell, FLAG_CANCELABLE)?
            && !self.dom_event_flag(cell, FLAG_IN_PASSIVE)?
        {
            self.dom_event_set_flag(cell, FLAG_DEFAULT_PREVENTED, true)?;
        }
        Ok(Val::undef())
    }

    pub(crate) fn dom_event_stop_propagation(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.dom_event_cell(this)?;
        self.dom_event_set_flag(cell, FLAG_STOP, true)?;
        Ok(Val::undef())
    }

    pub(crate) fn dom_event_stop_immediate(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.dom_event_cell(this)?;
        self.dom_event_set_flag(cell, FLAG_STOP, true)?;
        self.dom_event_set_flag(cell, FLAG_STOP_IMMEDIATE, true)?;
        Ok(Val::undef())
    }

    /// `Event.composedPath()`. This tier has no shadow trees, so the path is
    /// the dispatch target's plain ancestor chain, plus the realm global when
    /// the chain reaches the realm document. The path is empty before a
    /// dispatch starts and after it completes (WHATWG DOM §2.9, dispatch sets
    /// the path to the empty list at the end).
    pub(crate) fn dom_event_composed_path(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.dom_event_cell(this)?;
        let array = self.new_array()?;
        if !self.dom_event_flag(cell, FLAG_DISPATCHING)? {
            return Ok(array);
        }
        let orig_val = self.get_str(Val::from_cell(cell), "\0origTargetKey")?;
        let key = if let Some(s) = self.primitive_string(orig_val)? {
            s
        } else {
            self.dom_event_target_key(cell, 0)?
        };
        if key.is_empty() {
            return Ok(array);
        }
        let type_name = self.scope.get(cell).map_err(fail_gc)?.text().to_owned();
        let composed = self.dom_event_flag(cell, FLAG_COMPOSED)?;
        let keys = self.dom_event_dispatch_keys_composed(&key, &type_name, composed)?;
        let current_key = self.dom_event_target_key(cell, 1)?;
        let current_closed_root = self.dom_closed_shadow_filter_root(&current_key)?;
        let mut out_idx = 0usize;
        for path_key in &keys {
            if let Some(allowed_handle) = current_closed_root
                && let Ok(h) = path_key.parse::<u64>()
                && self.dom_hidden_inside_closed_tree(h, allowed_handle)?
            {
                continue;
            }
            let Some(value) = self.dom_event_key_value(path_key)? else {
                return Err(host("DOM event path holds an empty key"));
            };
            self.set_str(array, &out_idx.to_string(), value, true)?;
            out_idx += 1;
        }
        Ok(array)
    }

    fn dom_uncomposed_root(&mut self, mut node: u64) -> Result<u64, Fail<'gc>> {
        while let Some(parent) = self.dom_host_call(|h| h.parent(node))? {
            node = parent;
        }
        Ok(node)
    }

    fn dom_key_in_shadow_tree(&mut self, key: &str) -> Result<bool, Fail<'gc>> {
        let Ok(handle) = key.parse::<u64>() else {
            return Ok(false);
        };
        let root = self.dom_uncomposed_root(handle)?;
        Ok(self.dom_host_call(|h| h.shadow_root_info(root))?.is_some())
    }

    fn dom_is_shadow_including_inclusive_ancestor(
        &mut self,
        ancestor: u64,
        mut node: u64,
    ) -> Result<bool, Fail<'gc>> {
        loop {
            if node == ancestor {
                return Ok(true);
            }
            if let Some(parent) = self.dom_host_call(|h| h.parent(node))? {
                node = parent;
                continue;
            }
            if let Some(info) = self.dom_host_call(|h| h.shadow_root_info(node))? {
                node = info.host;
                continue;
            }
            return Ok(false);
        }
    }

    /// WHATWG DOM §2.8: retarget `a` against `b_key`.
    pub(crate) fn dom_retarget_handle(
        &mut self,
        mut a: u64,
        b_key: Option<&str>,
    ) -> Result<u64, Fail<'gc>> {
        let b_handle = b_key.and_then(|k| k.parse::<u64>().ok());
        loop {
            let root = self.dom_uncomposed_root(a)?;
            let Some(info) = self.dom_host_call(|h| h.shadow_root_info(root))? else {
                return Ok(a);
            };
            if let Some(b) = b_handle
                && self.dom_is_shadow_including_inclusive_ancestor(root, b)?
            {
                return Ok(a);
            }
            a = info.host;
        }
    }

    fn dom_closed_shadow_filter_root(
        &mut self,
        current_key: &str,
    ) -> Result<Option<u64>, Fail<'gc>> {
        if current_key.is_empty() {
            return Ok(None);
        }
        Ok(Some(current_key.parse::<u64>().unwrap_or(u64::MAX)))
    }

    fn dom_hidden_inside_closed_tree(
        &mut self,
        mut candidate: u64,
        current_handle: u64,
    ) -> Result<bool, Fail<'gc>> {
        loop {
            let root = self.dom_uncomposed_root(candidate)?;
            let Some(info) = self.dom_host_call(|h| h.shadow_root_info(root))? else {
                return Ok(false);
            };
            if current_handle != u64::MAX
                && self.dom_is_shadow_including_inclusive_ancestor(root, current_handle)?
            {
                return Ok(false);
            }
            if info.mode == "closed" {
                return Ok(true);
            }
            candidate = info.host;
        }
    }

    pub(crate) fn dom_event_dispatch_keys(
        &mut self,
        target_key: &str,
        type_name: &str,
    ) -> Result<Vec<String>, Fail<'gc>> {
        self.dom_event_dispatch_keys_composed(target_key, type_name, false)
    }

    pub(crate) fn dom_event_dispatch_keys_composed(
        &mut self,
        target_key: &str,
        type_name: &str,
        composed: bool,
    ) -> Result<Vec<String>, Fail<'gc>> {
        let single = target_key == WINDOW_TARGET_KEY
            || super::dom_events_target::dom_key_is_event_target(target_key);
        if single {
            return Ok(vec![target_key.to_owned()]);
        }
        let target = target_key
            .parse::<u64>()
            .map_err(|_| host("DOM event holds a corrupt handle"))?;
        let mut handles = Vec::new();
        let mut cur = target;
        loop {
            handles.push(cur);
            if let Some(parent) = self.dom_host_call(|h| h.parent(cur))? {
                cur = parent;
                continue;
            }
            if composed && let Some(info) = self.dom_host_call(|h| h.shadow_root_info(cur))? {
                cur = info.host;
                continue;
            }
            break;
        }
        let append_window = type_name != "load"
            && handles.last().copied() == Some(self.dom_primary_document_handle()?);
        let mut keys: Vec<String> = handles
            .into_iter()
            .map(|handle| handle.to_string())
            .collect();
        if append_window {
            keys.push(WINDOW_TARGET_KEY.to_owned());
        }
        Ok(keys)
    }

    /// The realm document's host handle.
    pub(crate) fn dom_primary_document_handle(&mut self) -> Result<u64, Fail<'gc>> {
        let cell = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_DOCUMENT_ROOT)
            .map_err(fail_gc)?;
        self.dom_cell_handle(cell)
    }

    pub(crate) fn dom_event_type(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.dom_event_cell(this)?;
        let type_name = self.scope.get(cell).map_err(fail_gc)?.text().to_owned();
        self.new_string(&type_name)
    }

    pub(crate) fn dom_event_target(
        &mut self,
        this: Val<'gc>,
        current: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.dom_event_cell(this)?;
        let key = self.dom_event_target_key(cell, usize::from(current))?;
        match self.dom_event_target_value(&key)? {
            Some(value) => Ok(value),
            None => Ok(Val::null()),
        }
    }

    pub(crate) fn dom_event_phase_value(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.dom_event_cell(this)?;
        let phase = self.dom_event_phase(cell)?;
        Ok(Val::number(f64::from(phase)))
    }

    pub(crate) fn dom_event_bubbles(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.dom_event_cell(this)?;
        Ok(Val::bool(self.dom_event_flag(cell, FLAG_BUBBLES)?))
    }

    /// `Event.composed` (WHATWG DOM §2.9): `EventInit.composed`, set by the
    /// constructor, `initEvent`, or a host-fired event.
    pub(crate) fn dom_event_composed(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.dom_event_cell(this)?;
        Ok(Val::bool(self.dom_event_flag(cell, FLAG_COMPOSED)?))
    }

    pub(crate) fn dom_event_cancelable(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.dom_event_cell(this)?;
        Ok(Val::bool(self.dom_event_flag(cell, FLAG_CANCELABLE)?))
    }

    pub(crate) fn dom_event_default_prevented(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.dom_event_cell(this)?;
        Ok(Val::bool(
            self.dom_event_flag(cell, FLAG_DEFAULT_PREVENTED)?,
        ))
    }

    pub(crate) fn dom_event_is_trusted(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.dom_event_cell(this)?;
        Ok(Val::bool(self.dom_event_flag(cell, FLAG_TRUSTED)?))
    }

    pub(crate) fn dom_event_time_stamp(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.dom_event_cell(this)?;
        // Deterministic tier: there is no monotonic clock, so every event
        // reports the epoch-relative origin as 0 (documented in the lane).
        let time_stamp = self.scope.get(cell).map_err(fail_gc)?.number();
        Ok(Val::number(time_stamp))
    }

    pub(crate) fn dom_event_detail_value(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.dom_event_cell(this)?;
        self.dom_event_detail(cell)
    }

    pub(crate) fn dom_event_cancel_bubble(
        &mut self,
        this: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.dom_event_cell(this)?;
        Ok(Val::bool(self.dom_event_flag(cell, FLAG_STOP)?))
    }

    pub(crate) fn dom_event_set_cancel_bubble(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.dom_event_cell(this)?;
        let stop = self.to_boolean(value)?;
        if stop {
            self.dom_event_set_flag(cell, FLAG_STOP, true)?;
        }
        Ok(Val::undef())
    }

    pub(crate) fn dom_event_return_value(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.dom_event_cell(this)?;
        Ok(Val::bool(
            !self.dom_event_flag(cell, FLAG_DEFAULT_PREVENTED)?,
        ))
    }

    pub(crate) fn dom_event_set_return_value(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.dom_event_cell(this)?;
        if !self.to_boolean(value)?
            && self.dom_event_flag(cell, FLAG_CANCELABLE)?
            && !self.dom_event_flag(cell, FLAG_IN_PASSIVE)?
        {
            self.dom_event_set_flag(cell, FLAG_DEFAULT_PREVENTED, true)?;
        }
        Ok(Val::undef())
    }

    /// `EventTarget.addEventListener(type, callback, options)`.
    ///
    /// Spec: WHATWG DOM §2.7. `options` is a boolean `capture` or a dictionary
    /// with `capture` and `once`. A duplicate `(type, callback, capture)`
    /// registration is a no-op (WHATWG DOM §2.7), and `once` is implemented by
    /// removing the record before invoking the callback.
    pub(crate) fn dom_add_listener(
        &mut self,
        this: Val<'gc>,
        type_arg: Val<'gc>,
        callback: Val<'gc>,
        options: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if arg_count < 2 {
            return Err(self.type_error(&format!(
                "2 arguments required, but only {arg_count} present"
            )));
        }
        let handle = self.dom_handle(this)?;
        let default_passive_target = self.dom_node_default_passive_target(handle)?;
        let key = handle.to_string();
        self.dom_add_listener_for(&key, default_passive_target, type_arg, callback, options)
    }

    /// `addEventListener` for one listener-registry key.
    ///
    /// Spec: WHATWG DOM §2.7. A node registers under its decimal host handle,
    /// the `Window` target (`exec/window_event.rs`) under
    /// [`WINDOW_TARGET_KEY`], and an author-created `EventTarget` under its
    /// opaque key, so every target shares the duplicate, `once`, `passive`, and
    /// signal rules.
    ///
    /// `default_passive_target` is true when this target belongs to the
    /// default-passive set (a `Window`, a `Document`, the document element, or
    /// the body element); the event type is tested here because the type is
    /// converted inside this method.
    pub(crate) fn dom_add_listener_for(
        &mut self,
        key: &str,
        default_passive_target: bool,
        type_arg: Val<'gc>,
        callback: Val<'gc>,
        options: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let type_name = self.to_string(type_arg)?;
        let callback = self.dom_listener_callback(callback)?;
        let options = self.dom_listener_options(options)?;
        // Spec: WHATWG DOM §3.3.2, an already-aborted signal never adds.
        if let Some(signal) = options.signal
            && self.abort_value_aborted(signal)?
        {
            return Ok(Val::undef());
        }
        let Some(callback) = callback else {
            return Ok(Val::undef());
        };
        let capture = options.capture;
        let passive = options
            .passive
            .unwrap_or_else(|| Self::dom_default_passive(&type_name, default_passive_target));
        let mut flags = 0;
        if capture {
            flags |= LISTENER_CAPTURE;
        }
        if options.once {
            flags |= LISTENER_ONCE;
        }
        if passive {
            flags |= LISTENER_PASSIVE;
        }
        let existing = self.dom_listener_snapshot(key, &type_name)?;
        // WHATWG DOM §2.7: adding an event listener with the same type,
        // callback, and capture flag as an existing non-removed listener is a
        // no-op. An IDL handler has its own wrapper identity, even when its
        // current value is the same function as an ordinary listener.
        for record in existing {
            if record.cell.is_none() {
                continue;
            }
            let record_flags = self.dom_record_flags(record)?;
            if u32::from(record_flags & LISTENER_CAPTURE != 0) != u32::from(capture)
                || record_flags & (LISTENER_REMOVED | LISTENER_IDL_HANDLER) != 0
            {
                continue;
            }
            let registered = self.get_str(record, "2")?;
            if self.same_value(registered, callback)? {
                return Ok(Val::undef());
            }
        }
        self.with_native_roots(|vm| {
            let cb_root = vm.root_native(callback);
            let sig_root = vm.root_native(options.signal.unwrap_or_else(Val::undef));
            let registry = vm.dom_listener_registry()?;
            let reg_root = vm.root_native(registry);
            let record = vm.new_array()?;
            let rec_root = vm.root_native(record);
            let handle_text = vm.new_string(key)?;
            vm.set_str(rec_root.get(vm), "0", handle_text, true)?;
            let type_value = vm.new_string(&type_name)?;
            vm.set_str(rec_root.get(vm), "1", type_value, true)?;
            vm.set_str(rec_root.get(vm), "2", cb_root.get(vm), true)?;
            vm.set_str(
                rec_root.get(vm),
                RECORD_FLAGS_SLOT,
                Val::number(f64::from(flags)),
                true,
            )?;
            vm.set_str(rec_root.get(vm), RECORD_SIGNAL_SLOT, sig_root.get(vm), true)?;
            let index = vm.dom_listener_count(reg_root.get(vm))?;
            vm.set_str(reg_root.get(vm), &index.to_string(), rec_root.get(vm), true)?;
            vm.dom_listener_bucket_push(reg_root.get(vm), key, &type_name, rec_root.get(vm))?;
            if is_animation_event_type(&type_name) {
                vm.has_animation_event_listeners = true;
            }
            Ok(Val::undef())
        })
    }

    /// `EventTarget.removeEventListener(type, callback, options)`.
    ///
    /// Spec: WHATWG DOM §2.7, remove an event listener. Only `capture` is
    /// compared; the first matching record loses its `removed` flag.
    pub(crate) fn dom_remove_listener(
        &mut self,
        this: Val<'gc>,
        type_arg: Val<'gc>,
        callback: Val<'gc>,
        options: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if arg_count < 2 {
            return Err(self.type_error(&format!(
                "2 arguments required, but only {arg_count} present"
            )));
        }
        let key = self.dom_handle(this)?.to_string();
        self.dom_remove_listener_for(&key, type_arg, callback, options)
    }

    /// `removeEventListener` for one listener-registry key.
    ///
    /// Spec: WHATWG DOM §2.7, remove an event listener. Only `capture` is
    /// read from `options`; the first matching record loses its `removed`
    /// flag.
    pub(crate) fn dom_remove_listener_for(
        &mut self,
        key: &str,
        type_arg: Val<'gc>,
        callback: Val<'gc>,
        options: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let type_name = self.to_string(type_arg)?;
        let callback = self.dom_listener_callback(callback)?;
        let capture = self.dom_remove_listener_capture(options)?;
        let Some(callback) = callback else {
            return Ok(Val::undef());
        };
        let capture = u32::from(capture);
        let records = self.dom_listener_snapshot(key, &type_name)?;
        for record in records {
            if record.cell.is_none() {
                continue;
            }
            let record_flags = self.dom_record_flags(record)?;
            if record_flags & (LISTENER_REMOVED | LISTENER_IDL_HANDLER) != 0 {
                continue;
            }
            if u32::from(record_flags & LISTENER_CAPTURE != 0) != capture {
                continue;
            }
            let registered = self.get_str(record, "2")?;
            if !self.same_value(registered, callback)? {
                continue;
            }
            self.dom_set_record_flags(record, record_flags | LISTENER_REMOVED)?;
            break;
        }
        Ok(Val::undef())
    }

    /// `EventTarget.dispatchEvent(event)`, returning `!defaultPrevented`.
    ///
    /// Spec: WHATWG DOM §2.9, dispatch.
    pub(crate) fn dom_dispatch_event(
        &mut self,
        this: Val<'gc>,
        event: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        let target = self.dom_handle(this)?;
        let event_cell = self.dom_event_argument(event)?;
        let type_name = self
            .scope
            .get(event_cell)
            .map_err(fail_gc)?
            .text()
            .to_owned();
        let composed = self.dom_event_flag(event_cell, FLAG_COMPOSED)?;
        let path =
            self.dom_event_dispatch_keys_composed(&target.to_string(), &type_name, composed)?;
        self.dom_dispatch_path(event, &path)
    }

    /// The WHATWG DOM §2.9 dispatch algorithm over `path`, target first, with
    /// `Window.event` tracking (WHATWG HTML §7.3).
    ///
    /// When the global's `event` is `undefined`, it is set to the event being
    /// dispatched and restored afterwards (nesting leaves the outer event in
    /// place); an author-replaced value is never touched.
    pub(crate) fn dom_dispatch_path(
        &mut self,
        event: Val<'gc>,
        path: &[String],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_dispatch_path_tracked(event, path, false)
    }

    /// Host dispatch over `path`, preserving the trusted bit.
    ///
    /// Spec: WHATWG DOM §2.9 — only a script `dispatchEvent` clears
    /// `isTrusted`; host-fired events (load, transitionend) stay trusted.
    pub(crate) fn dom_dispatch_path_host_trusted(
        &mut self,
        event: Val<'gc>,
        path: &[String],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_dispatch_path_tracked(event, path, true)
    }

    fn dom_dispatch_path_tracked(
        &mut self,
        event: Val<'gc>,
        path: &[String],
        keep_trusted: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.with_native_roots(|vm| {
            let event = vm.root_native(event);
            let window = vm.window_object()?;
            let window = vm.root_native(window);
            let previous = vm.get_str(window.get(vm), "\0currentEvent")?;
            let previous = vm.root_native(previous);
            if let Some(win_cell) = window.get(vm).cell {
                vm.def_val(
                    win_cell,
                    &PKey::Str("\0currentEvent".into()),
                    event.get(vm),
                    true,
                    false,
                    true,
                )?;
            }
            let result = vm.dom_dispatch_path_inner(event.get(vm), path, keep_trusted);
            if let Some(win_cell) = window.get(vm).cell {
                let restore = vm.def_val(
                    win_cell,
                    &PKey::Str("\0currentEvent".into()),
                    previous.get(vm),
                    true,
                    false,
                    true,
                );
                match (result, restore) {
                    (Ok(value), Ok(())) => Ok(value),
                    (Err(fail), _) => Err(fail),
                    (Ok(_), Err(fail)) => Err(fail),
                }
            } else {
                result
            }
        })
    }

    /// The WHATWG DOM §2.9 dispatch algorithm over `path`, target first.
    ///
    /// A path entry is a listener-registry key: a decimal host handle for a
    /// node, or [`WINDOW_TARGET_KEY`] for the realm global. A node dispatch
    /// builds the ancestor chain; the `Window` target passes a single entry,
    /// so its capture and bubble listeners both run `AT_TARGET`.
    fn dom_dispatch_path_inner(
        &mut self,
        event: Val<'gc>,
        path: &[String],
        keep_trusted: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.with_native_roots(|vm| {
            let event = vm.root_native(event);
            let event_cell = vm.dom_event_argument(event.get(vm))?;
            if vm.dom_event_flag(event_cell, FLAG_DISPATCHING)? {
                return Err(
                    vm.dom_exception("InvalidStateError", "The event is already being dispatched")
                );
            }
            if !vm.dom_event_flag(event_cell, FLAG_INITIALIZED)? {
                return Err(
                    vm.dom_exception("InvalidStateError", "The event has not been initialized")
                );
            }
            let type_name = vm.scope.get(event_cell).map_err(fail_gc)?.text().to_owned();
            // Spec: WHATWG DOM §2.9 dispatch step 1 and §2.9 dispatchEvent step 2:
            // mark the event running, drop the trusted bit for a script dispatch
            // (a script dispatch is never trusted; host dispatch keeps it), and
            // leave the stop flags as they are — an event that was stopped before
            // dispatch runs no listener and is cleared at the end. The canceled
            // (`defaultPrevented`) flag persists across dispatches, as in the spec.
            let mut flags = (vm.dom_event_flags(event_cell)? & !(PHASE_MASK | FLAG_DISPATCHING))
                | FLAG_DISPATCHING;
            if !keep_trusted {
                flags &= !FLAG_TRUSTED;
            }
            vm.dom_event_set_flags(event_cell, flags)?;
            let orig_target_key = path.first().cloned().unwrap_or_default();
            let orig_target_str = vm.new_string(&orig_target_key)?;
            vm.def_val(
                event_cell,
                &PKey::Str("\0origTargetKey".into()),
                orig_target_str,
                true,
                false,
                true,
            )?;
            vm.dom_event_set_target_key(event_cell, 0, path.first().map(String::as_str))?;
            vm.dom_event_set_target_key(event_cell, 1, None)?;

            let orig_related_val = vm.dom_ui_load(event.get(vm), H_RELATED)?;
            let orig_related_root = vm.root_native(orig_related_val);
            let orig_related_handle = if let Some(rel_cell) = orig_related_val.cell
                && vm.kind(rel_cell)? == crate::cell::KIND_DOM_NODE
            {
                Some(vm.dom_cell_handle(rel_cell)?)
            } else {
                None
            };
            let orig_target_handle = orig_target_key.parse::<u64>().ok();

            if let (Some(th), Some(rh)) = (orig_target_handle, orig_related_handle) {
                let rt = vm.dom_retarget_handle(rh, Some(&orig_target_key))?;
                if rt == th {
                    let event_cell = vm.dom_event_argument(event.get(vm))?;
                    let mut clean = vm.dom_event_flags(event_cell)?;
                    clean &= !(FLAG_DISPATCHING
                        | PHASE_MASK
                        | FLAG_STOP
                        | FLAG_STOP_IMMEDIATE
                        | FLAG_IN_PASSIVE);
                    vm.dom_event_set_flags(event_cell, clean)?;
                    vm.dom_event_set_target_key(event_cell, 0, None)?;
                    vm.dom_event_set_target_key(event_cell, 1, None)?;
                    return Ok(Val::bool(clean & FLAG_DEFAULT_PREVENTED == 0));
                }
            }

            // Every click — trusted native input and script-generated alike —
            // runs WHATWG DOM §2.9 single-activation-target selection, so
            // checkbox/radio checkedness, label forwarding, summary toggling,
            // form submission, and hyperlink navigation intent happen in the
            // engine; the embedder only consumes the recorded intents.
            let activation = if type_name == "click" && flags & FLAG_MOUSE_EVENT != 0 {
                vm.select_and_pre_activate(path, flags & FLAG_BUBBLES != 0)?
            } else {
                None
            };

            let prepare_item = |vm: &mut Interp<'gc>, key: &str| -> Result<bool, Fail<'gc>> {
                let ec = vm.dom_event_argument(event.get(vm))?;
                let retargeted_t = if let Some(th) = orig_target_handle {
                    Some(vm.dom_retarget_handle(th, Some(key))?)
                } else {
                    None
                };
                if let Some(rt_h) = retargeted_t {
                    vm.dom_event_set_target_key(ec, 0, Some(&rt_h.to_string()))?;
                } else {
                    vm.dom_event_set_target_key(ec, 0, Some(&orig_target_key))?;
                }
                if let Some(rh) = orig_related_handle {
                    let rt_r = vm.dom_retarget_handle(rh, Some(key))?;
                    if retargeted_t == Some(rt_r) && orig_target_handle != Some(rh) {
                        return Ok(false);
                    }
                    let wrapped = if vm.dom_host_call(|h| h.shadow_root_info(rt_r))?.is_some() {
                        vm.dom_shadow_wrap(rt_r)?
                    } else {
                        vm.dom_wrap(rt_r)?
                    };
                    let ec = vm.dom_event_argument(event.get(vm))?;
                    vm.dom_ui_store(ec, H_RELATED, wrapped)?;
                }
                Ok(true)
            };

            let is_trusted_event = flags & FLAG_TRUSTED != 0;
            let legacy_type = is_trusted_event
                .then(|| Self::legacy_webkit_event_type(&type_name))
                .flatten();
            let on_attr = Self::dom_event_handler_type_is_attributable(&type_name)
                .then(|| format!("on{}", type_name.to_ascii_lowercase()));
            let legacy_on_attr = legacy_type
                .filter(|lt| Self::dom_event_handler_type_is_attributable(lt))
                .map(|lt| format!("on{}", lt.to_ascii_lowercase()));

            // Capture phase: root -> target's parent.
            for key in path.iter().skip(1).rev() {
                let ec = vm.dom_event_argument(event.get(vm))?;
                if vm.dom_event_flag(ec, FLAG_STOP)? {
                    break;
                }
                if !vm.dom_path_step_has_work(
                    key,
                    &type_name,
                    legacy_type,
                    None,
                    None,
                    ListenerPhase::Capturing,
                )? {
                    continue;
                }
                if prepare_item(vm, key)? {
                    let phase = if orig_target_handle.is_some_and(|th| {
                        key.parse::<u64>().ok() == vm.dom_retarget_handle(th, Some(key)).ok()
                    }) {
                        PHASE_AT_TARGET
                    } else {
                        1
                    };
                    vm.dom_invoke_path_item(
                        event,
                        key,
                        ListenerPhase::Capturing,
                        phase,
                        &type_name,
                    )?;
                }
            }
            // Target: capture listeners, then bubble listeners, both AT_TARGET.
            if let Some(key) = path.first() {
                let ec = vm.dom_event_argument(event.get(vm))?;
                if !vm.dom_event_flag(ec, FLAG_STOP)? {
                    let mut prepared = false;
                    let need_cap = vm.dom_path_step_has_work(
                        key,
                        &type_name,
                        legacy_type,
                        None,
                        None,
                        ListenerPhase::Capturing,
                    )?;
                    if need_cap && prepare_item(vm, key)? {
                        prepared = true;
                        vm.dom_invoke_path_item(
                            event,
                            key,
                            ListenerPhase::Capturing,
                            PHASE_AT_TARGET,
                            &type_name,
                        )?;
                    }
                    // Re-evaluate after capture: a capture listener on the
                    // target may add a bubble listener or call stopPropagation
                    // (WHATWG DOM §2.9).
                    let ec = vm.dom_event_argument(event.get(vm))?;
                    if !vm.dom_event_flag(ec, FLAG_STOP)? {
                        let need_bub = vm.dom_path_step_has_work(
                            key,
                            &type_name,
                            legacy_type,
                            on_attr.as_deref(),
                            legacy_on_attr.as_deref(),
                            ListenerPhase::Bubbling,
                        )?;
                        if need_bub && (prepared || prepare_item(vm, key)?) {
                            vm.dom_invoke_path_item(
                                event,
                                key,
                                ListenerPhase::Bubbling,
                                PHASE_AT_TARGET,
                                &type_name,
                            )?;
                        }
                    }
                }
            }
            // Bubble phase only when the event bubbles; the target already ran.
            let event_cell = vm.dom_event_argument(event.get(vm))?;
            if vm.dom_event_flag(event_cell, FLAG_BUBBLES)? {
                for key in path.iter().skip(1) {
                    let ec = vm.dom_event_argument(event.get(vm))?;
                    if vm.dom_event_flag(ec, FLAG_STOP)? {
                        break;
                    }
                    if !vm.dom_path_step_has_work(
                        key,
                        &type_name,
                        legacy_type,
                        on_attr.as_deref(),
                        legacy_on_attr.as_deref(),
                        ListenerPhase::Bubbling,
                    )? {
                        continue;
                    }
                    if prepare_item(vm, key)? {
                        let phase = if orig_target_handle.is_some_and(|th| {
                            key.parse::<u64>().ok() == vm.dom_retarget_handle(th, Some(key)).ok()
                        }) {
                            PHASE_AT_TARGET
                        } else {
                            3
                        };
                        vm.dom_invoke_path_item(
                            event,
                            key,
                            ListenerPhase::Bubbling,
                            phase,
                            &type_name,
                        )?;
                    }
                }
            }

            let post_target_key = if let Some(th) = orig_target_handle {
                vm.dom_retarget_handle(th, None)?.to_string()
            } else {
                orig_target_key
            };
            let event_cell = vm.dom_event_argument(event.get(vm))?;
            if orig_related_handle.is_some() {
                vm.dom_ui_store(event_cell, H_RELATED, orig_related_root.get(vm))?;
            }
            let mut final_flags = vm.dom_event_flags(event_cell)?;
            final_flags &= !FLAG_DISPATCHING;
            final_flags &= !PHASE_MASK;
            final_flags &= !FLAG_STOP_IMMEDIATE;
            final_flags &= !FLAG_STOP;
            final_flags &= !FLAG_IN_PASSIVE;
            vm.dom_event_set_flags(event_cell, final_flags)?;
            vm.dom_event_set_target_key(event_cell, 0, Some(&post_target_key))?;
            vm.dom_event_set_target_key(event_cell, 1, None)?;
            let accepted = final_flags & FLAG_DEFAULT_PREVENTED == 0;
            if let Some(activation) = activation {
                vm.finish_activation(activation, accepted)?;
            }
            Ok(Val::bool(accepted))
        })
    }

    /// Spec: WHATWG DOM §2.9 dispatch single-activation-target selection + legacy pre-activation.
    fn select_and_pre_activate(
        &mut self,
        path: &[String],
        bubbles: bool,
    ) -> Result<Option<ActivationTarget>, Fail<'gc>> {
        let click_target = path.first().and_then(|k| k.parse::<u64>().ok());
        for (index, key) in path.iter().enumerate() {
            if index != 0 && !bubbles {
                break;
            }
            let Ok(handle) = key.parse::<u64>() else {
                continue;
            };
            if self.dom_host_call(|h| h.node_type(handle))? != NODE_TYPE_ELEMENT {
                continue;
            }
            if self.dom_host_call(|h| h.namespace_uri(handle))?.as_deref()
                != Some(super::dom::HTML_NAMESPACE_URI)
            {
                continue;
            }
            let local = self.dom_host_call(|h| h.local_name(handle))?;
            match local.as_str() {
                "input" => {
                    let kind = self
                        .dom_host_call(|h| h.get_attribute(handle, "type"))?
                        .unwrap_or_default()
                        .to_ascii_lowercase();
                    match kind.as_str() {
                        "checkbox" | "radio" => {
                            let radio = kind == "radio";
                            let checked = self.dom_host_call(|h| h.control_checked(handle))?;
                            let previous_radio = if radio && !checked {
                                self.checked_radio_peer(handle)?
                            } else {
                                None
                            };
                            self.dom_host_call(|h| {
                                h.set_control_checked(handle, radio || !checked)
                            })?;
                            return Ok(Some(ActivationTarget::Checkable {
                                handle,
                                checked,
                                previous_radio,
                            }));
                        }
                        "submit" | "image" => {
                            return Ok(Some(ActivationTarget::FormSubmit { submitter: handle }));
                        }
                        "reset" => {
                            return Ok(Some(ActivationTarget::FormReset { control: handle }));
                        }
                        "button" | "color" | "file" => {
                            return Ok(Some(ActivationTarget::ButtonNoop));
                        }
                        _ => {}
                    }
                }
                "button" => {
                    let kind = self
                        .dom_host_call(|h| h.get_attribute(handle, "type"))?
                        .unwrap_or_default()
                        .to_ascii_lowercase();
                    match kind.as_str() {
                        "reset" => {
                            return Ok(Some(ActivationTarget::FormReset { control: handle }));
                        }
                        "button" => {
                            return Ok(Some(ActivationTarget::ButtonNoop));
                        }
                        _ => {
                            return Ok(Some(ActivationTarget::FormSubmit { submitter: handle }));
                        }
                    }
                }
                "a" | "area" => {
                    if self.dom_host_call(|h| h.has_attribute_ns(handle, None, "href"))? {
                        return Ok(Some(ActivationTarget::Hyperlink { handle }));
                    }
                }
                "summary" => {
                    if let Some(parent) = self.dom_host_call(|h| h.parent(handle))?
                        && self.dom_host_call(|h| h.node_type(parent))? == NODE_TYPE_ELEMENT
                        && self.dom_host_call(|h| h.local_name(parent))? == "details"
                        && self.dom_host_call(|h| h.namespace_uri(parent))?.as_deref()
                            == Some(super::dom::HTML_NAMESPACE_URI)
                        && self.is_first_summary_child(parent, handle)?
                    {
                        return Ok(Some(ActivationTarget::Summary { details: parent }));
                    }
                }
                "label" => {
                    if let Some(ct) = click_target {
                        return Ok(Some(ActivationTarget::Label {
                            label: handle,
                            click_target: ct,
                        }));
                    }
                }
                _ => {}
            }
        }
        Ok(None)
    }

    fn is_first_summary_child(&mut self, details: u64, summary: u64) -> Result<bool, Fail<'gc>> {
        let mut child = self.dom_host_call(|h| h.first_element_child(details))?;
        while let Some(c) = child {
            if self.dom_host_call(|h| h.local_name(c))? == "summary"
                && self.dom_host_call(|h| h.namespace_uri(c))?.as_deref()
                    == Some(super::dom::HTML_NAMESPACE_URI)
            {
                return Ok(c == summary);
            }
            child = self.dom_host_call(|h| h.next_element_sibling(c))?;
        }
        Ok(false)
    }

    /// Spec: WHATWG HTML §4.10.5.1.16 radio button group.
    fn checked_radio_peer(&mut self, handle: u64) -> Result<Option<u64>, Fail<'gc>> {
        let Some(name) = self
            .dom_host_call(|h| h.get_attribute(handle, "name"))?
            .filter(|name| !name.is_empty())
        else {
            return Ok(None);
        };
        let owner = self.dom_host_call(|h| h.form_owner(handle))?;
        let root = self
            .dom_ancestor_path(handle)?
            .last()
            .copied()
            .unwrap_or(handle);
        for peer in self.dom_host_call(|h| h.get_elements_by_tag_name(root, "input"))? {
            if peer != handle
                && self
                    .dom_host_call(|h| h.get_attribute(peer, "name"))?
                    .as_ref()
                    == Some(&name)
                && self
                    .dom_host_call(|h| h.get_attribute(peer, "type"))?
                    .is_some_and(|kind| kind.eq_ignore_ascii_case("radio"))
                && self.dom_host_call(|h| h.form_owner(peer))? == owner
                && self.dom_host_call(|h| h.control_checked(peer))?
            {
                return Ok(Some(peer));
            }
        }
        Ok(None)
    }

    fn finish_activation(
        &mut self,
        activation: ActivationTarget,
        accepted: bool,
    ) -> Result<(), Fail<'gc>> {
        match activation {
            ActivationTarget::Checkable {
                handle,
                checked,
                previous_radio,
            } => {
                if !accepted {
                    self.dom_host_call(|h| h.set_control_checked(handle, checked))?;
                    if let Some(peer) = previous_radio {
                        self.dom_host_call(|h| h.set_control_checked(peer, true))?;
                    }
                } else if self.is_connected_to_document(handle)? {
                    for name in ["input", "change"] {
                        let (_, event) = self.dom_ui_alloc(
                            name,
                            true,
                            false,
                            name == "input",
                            crate::native::DOM_EVENT_PROTO_ROOT,
                        )?;
                        let path = self.dom_event_dispatch_keys_composed(
                            &handle.to_string(),
                            name,
                            name == "input",
                        )?;
                        self.dom_dispatch_path_host_trusted(event, &path)?;
                    }
                }
            }
            ActivationTarget::ButtonNoop => {}
            ActivationTarget::FormSubmit { submitter } => {
                if accepted
                    && self.is_connected_to_document(submitter)?
                    && !self.dom_host_call(|h| h.disabled_control(submitter))?
                    && let Some(form) = self.dom_host_call(|h| h.form_owner(submitter))?
                    && self.is_connected_to_document(form)?
                {
                    let form_val = self.dom_wrap(form)?;
                    let sub_val = self.dom_wrap(submitter)?;
                    let _ = self.dom_form_request_submit(form_val, sub_val)?;
                }
            }
            ActivationTarget::FormReset { control } => {
                if accepted
                    && self.is_connected_to_document(control)?
                    && !self.dom_host_call(|h| h.disabled_control(control))?
                    && let Some(form) = self.dom_host_call(|h| h.form_owner(control))?
                    && self.is_connected_to_document(form)?
                {
                    let form_val = self.dom_wrap(form)?;
                    let _ = self.dom_form_reset(form_val)?;
                }
            }
            ActivationTarget::Summary { details } => {
                if accepted {
                    let is_open =
                        self.dom_host_call(|h| h.has_attribute_ns(details, None, "open"))?;
                    if is_open {
                        self.dom_host_call(|h| h.remove_attribute_ns(details, None, "open"))?;
                    } else {
                        self.dom_host_call(|h| h.set_attribute_ns(details, None, "open", ""))?;
                    }
                }
            }
            ActivationTarget::Hyperlink { handle } => {
                if accepted && self.is_connected_to_document(handle)? {
                    self.activate_hyperlink(handle)?;
                }
            }
            ActivationTarget::Label {
                label,
                click_target,
            } => {
                if accepted {
                    self.activate_label(label, click_target)?;
                }
            }
        }
        Ok(())
    }

    fn activate_hyperlink(&mut self, handle: u64) -> Result<(), Fail<'gc>> {
        let Some(raw) = self.dom_host_call(|h| h.get_attribute_ns(handle, None, "href"))? else {
            return Ok(());
        };
        let doc = self.dom_document_of(handle)?;
        let base = self.dom_document_base_url(doc, false)?;
        let Ok(url) = ae_url::Url::parse_with_base(&raw, Some(&base)) else {
            return Ok(());
        };
        if url.scheme() == "javascript" {
            let full = url.href();
            let encoded = full.strip_prefix("javascript:").unwrap_or("");
            let script = ae_url::percent_decode_str(encoded);
            if !script.is_empty() {
                match self.eval_global_source(&script) {
                    Ok(_) => {}
                    Err(Fail::Throw(err)) => self.dom_record_listener_error(err)?,
                    Err(fail) => return Err(fail),
                }
            }
            return Ok(());
        }
        let _ = self.nav_apply_url_navigation(&url.href(), false);
        Ok(())
    }

    fn eval_global_source(&mut self, source: &str) -> Result<Val<'gc>, Fail<'gc>> {
        let win = self.window_object()?;
        let eval_fn = self.get_str(win, "eval")?;
        let code = self.new_string(source)?;
        self.call_value(eval_fn, Val::undef(), &[code], CallMode::Call)
    }

    fn is_interactive_content(&mut self, el: u64) -> Result<bool, Fail<'gc>> {
        if self.dom_host_call(|h| h.node_type(el))? != NODE_TYPE_ELEMENT {
            return Ok(false);
        }
        if self.dom_host_call(|h| h.namespace_uri(el))?.as_deref()
            != Some(super::dom::HTML_NAMESPACE_URI)
        {
            return Ok(false);
        }
        let local = self.dom_host_call(|h| h.local_name(el))?;
        let interactive = match local.as_str() {
            "button" | "details" | "embed" | "iframe" | "label" | "select" | "textarea" => true,
            "a" => self.dom_host_call(|h| h.has_attribute_ns(el, None, "href"))?,
            "audio" | "video" => {
                self.dom_host_call(|h| h.has_attribute_ns(el, None, "controls"))?
            }
            "img" | "object" => self.dom_host_call(|h| h.has_attribute_ns(el, None, "usemap"))?,
            "input" => !self
                .dom_host_call(|h| h.get_attribute(el, "type"))?
                .is_some_and(|t| t.eq_ignore_ascii_case("hidden")),
            _ => false,
        };
        Ok(interactive)
    }

    fn find_labeled_control(&mut self, label: u64) -> Result<Option<u64>, Fail<'gc>> {
        let is_labelable = |vm: &mut Self, el: u64| -> Result<bool, Fail<'gc>> {
            if vm.dom_host_call(|h| h.namespace_uri(el))?.as_deref()
                != Some(super::dom::HTML_NAMESPACE_URI)
            {
                return Ok(false);
            }
            let local = vm.dom_host_call(|h| h.local_name(el))?;
            Ok(match local.as_str() {
                "button" | "meter" | "output" | "progress" | "select" | "textarea" => true,
                "input" => !vm
                    .dom_host_call(|h| h.get_attribute(el, "type"))?
                    .is_some_and(|t| t.eq_ignore_ascii_case("hidden")),
                _ => false,
            })
        };
        if let Some(for_id) = self.dom_host_call(|h| h.get_attribute_ns(label, None, "for"))? {
            if for_id.is_empty() {
                return Ok(None);
            }
            let root = self.dom_uncomposed_root(label)?;
            if let Some(found) = self.dom_host_call(|h| h.get_element_by_id_in(root, &for_id))?
                && is_labelable(self, found)?
            {
                return Ok(Some(found));
            }
            return Ok(None);
        }
        for el in self.dom_host_call(|h| h.get_elements_by_tag_name(label, "*"))? {
            if is_labelable(self, el)? {
                return Ok(Some(el));
            }
        }
        Ok(None)
    }

    fn activate_label(&mut self, label: u64, click_target: u64) -> Result<(), Fail<'gc>> {
        let mut cur = click_target;
        while cur != label {
            if self.is_interactive_content(cur)? {
                return Ok(());
            }
            let Some(parent) = self.dom_host_call(|h| h.parent(cur))? else {
                break;
            };
            cur = parent;
        }
        let Some(control) = self.find_labeled_control(label)? else {
            return Ok(());
        };
        if click_target == control
            || self.dom_is_shadow_including_inclusive_ancestor(control, click_target)?
        {
            return Ok(());
        }
        let wrapped = self.dom_wrap(control)?;
        let _ = self.dom_click(wrapped)?;
        Ok(())
    }

    pub(super) fn legacy_webkit_event_type(type_name: &str) -> Option<&'static str> {
        match type_name {
            "animationstart" => Some("webkitAnimationStart"),
            "animationiteration" => Some("webkitAnimationIteration"),
            "animationend" => Some("webkitAnimationEnd"),
            "transitionend" => Some("webkitTransitionEnd"),
            _ => None,
        }
    }

    fn dom_target_has_live_bucket_listener(
        &mut self,
        key: &str,
        type_name: &str,
        phase_filter: Option<ListenerPhase>,
    ) -> Result<bool, Fail<'gc>> {
        let registry = self.dom_listener_registry()?;
        let buckets = self.dom_listener_buckets(registry)?;
        let bucket_key = format!("{key}\0{type_name}");
        let bucket = self.get_str(buckets, &bucket_key)?;
        if bucket.cell.is_none() {
            return Ok(false);
        }
        let length = self.dom_listener_count(bucket)?;
        for index in 0..length {
            let record = self.get_str(bucket, &index.to_string())?;
            if record.cell.is_none() {
                continue;
            }
            let flags = self.dom_record_flags(record)?;
            if flags & LISTENER_REMOVED != 0 {
                continue;
            }
            let capture = flags & LISTENER_CAPTURE != 0;
            let matches_phase = match phase_filter {
                Some(ListenerPhase::Capturing) => capture,
                Some(ListenerPhase::Bubbling) => !capture,
                None => true,
            };
            if matches_phase {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn dom_path_step_has_work(
        &mut self,
        key: &str,
        type_name: &str,
        legacy_type: Option<&str>,
        on_attr: Option<&str>,
        legacy_on_attr: Option<&str>,
        mode: ListenerPhase,
    ) -> Result<bool, Fail<'gc>> {
        if self.dom_target_has_live_bucket_listener(key, type_name, Some(mode))? {
            return Ok(true);
        }
        if let Some(lt) = legacy_type
            && self.dom_target_has_live_bucket_listener(key, lt, Some(mode))?
        {
            return Ok(true);
        }
        if mode == ListenerPhase::Bubbling
            && (on_attr.is_some() || legacy_on_attr.is_some())
            && key != WINDOW_TARGET_KEY
            && !super::dom_events_target::dom_key_is_event_target(key)
            && let Ok(handle) = key.parse::<u64>()
            && self.dom_host_call_raw(|h| h.node_type(handle))? == NODE_TYPE_ELEMENT
        {
            if let Some(attr) = on_attr
                && self
                    .dom_host_call_raw(|h| h.get_attribute(handle, attr))?
                    .is_some()
            {
                return Ok(true);
            }
            if let Some(attr) = legacy_on_attr
                && self
                    .dom_host_call_raw(|h| h.get_attribute(handle, attr))?
                    .is_some()
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub(super) fn dom_target_has_any_listener_or_attr(
        &mut self,
        key: &str,
        type_name: &str,
    ) -> Result<bool, Fail<'gc>> {
        if self.dom_target_has_live_bucket_listener(key, type_name, None)? {
            return Ok(true);
        }
        if let Ok(handle) = key.parse::<u64>()
            && self.dom_host_call_raw(|h| h.node_type(handle))? == NODE_TYPE_ELEMENT
        {
            let attr = format!("on{}", type_name.to_ascii_lowercase());
            if self
                .dom_host_call_raw(|h| h.get_attribute(handle, &attr))?
                .is_some()
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Invokes one path step's listeners for `mode` and `phase`.
    fn dom_invoke_path_item(
        &mut self,
        event: NativeRoot<'gc>,
        key: &str,
        mode: ListenerPhase,
        phase: u32,
        type_name: &str,
    ) -> Result<(), Fail<'gc>> {
        let hide_win_ev = self.dom_key_in_shadow_tree(key)?;
        let saved_win_ev = if hide_win_ev {
            let win = self.window_object()?;
            let prev = self.get_str(win, "\0currentEvent")?;
            if let Some(wc) = win.cell {
                self.def_val(
                    wc,
                    &PKey::Str("\0currentEvent".into()),
                    Val::undef(),
                    true,
                    false,
                    true,
                )?;
            }
            Some(prev)
        } else {
            None
        };
        let res = self.dom_invoke_path_item_inner(event, key, mode, phase, type_name);
        if let Some(prev) = saved_win_ev {
            let win = self.window_object()?;
            if let Some(wc) = win.cell {
                let _ = self.def_val(
                    wc,
                    &PKey::Str("\0currentEvent".into()),
                    prev,
                    true,
                    false,
                    true,
                );
            }
        }
        res
    }

    fn dom_invoke_path_item_inner(
        &mut self,
        event: NativeRoot<'gc>,
        key: &str,
        mode: ListenerPhase,
        phase: u32,
        type_name: &str,
    ) -> Result<(), Fail<'gc>> {
        self.with_native_roots(|vm| {
            let event_cell = vm.dom_event_argument(event.get(vm))?;
            if vm.dom_event_flag(event_cell, FLAG_STOP)? {
                return Ok(());
            }
            let is_trusted = vm.dom_event_flag(event_cell, FLAG_TRUSTED)?;
            let mut effective_type = type_name;
            let mut rewrote_type = false;
            if is_trusted
                && let Some(legacy_type) = Self::legacy_webkit_event_type(type_name)
                && !vm.dom_target_has_any_listener_or_attr(key, type_name)?
                && vm.dom_target_has_any_listener_or_attr(key, legacy_type)?
            {
                effective_type = legacy_type;
                rewrote_type = true;
                let ec = vm.dom_event_argument(event.get(vm))?;
                vm.scope
                    .mutate_cell(ec, |c, _| c.assign_text(legacy_type))
                    .map_err(fail_gc)?;
            }
            let current = vm
                .dom_event_target_value(key)?
                .ok_or_else(|| host("DOM event path holds an empty key"))?;
            let current = vm.root_native(current);
            let event_cell = vm.dom_event_argument(event.get(vm))?;
            vm.dom_event_set_target_key(event_cell, 1, Some(key))?;
            vm.dom_event_set_phase(event_cell, phase)?;
            if mode == ListenerPhase::Bubbling {
                let handler_res = vm.dom_event_invoke_handler(
                    event.get(vm),
                    key,
                    current.get(vm),
                    effective_type,
                );
                if let Err(err) = handler_res {
                    if rewrote_type && let Ok(ec) = vm.dom_event_argument(event.get(vm)) {
                        let _ = vm.scope.mutate_cell(ec, |c, _| c.assign_text(type_name));
                    }
                    return Err(err);
                }
                let event_cell = vm.dom_event_argument(event.get(vm))?;
                if vm.dom_event_flag(event_cell, FLAG_STOP_IMMEDIATE)? {
                    if rewrote_type {
                        vm.scope
                            .mutate_cell(event_cell, |c, _| c.assign_text(type_name))
                            .map_err(fail_gc)?;
                    }
                    return Ok(());
                }
            }
            let records = vm.dom_listener_snapshot(key, effective_type)?;
            let records: Vec<NativeRoot<'gc>> = records
                .iter()
                .map(|record| vm.root_native(*record))
                .collect();
            for record in records {
                // `stopPropagation` does not stop the remaining listeners on the
                // same node; only `stopImmediatePropagation` does.
                let event_cell = vm.dom_event_argument(event.get(vm))?;
                if vm.dom_event_flag(event_cell, FLAG_STOP_IMMEDIATE)? {
                    break;
                }
                if record.get(vm).cell.is_none() {
                    continue;
                }
                let flags = vm.dom_record_flags(record.get(vm))?;
                if flags & LISTENER_REMOVED != 0 {
                    continue;
                }
                let capture = flags & LISTENER_CAPTURE != 0;
                match mode {
                    ListenerPhase::Capturing if !capture => continue,
                    ListenerPhase::Bubbling if capture => continue,
                    _ => {}
                }
                if flags & LISTENER_ONCE != 0 {
                    vm.dom_set_record_flags(record.get(vm), flags | LISTENER_REMOVED)?;
                }
                if flags & LISTENER_PASSIVE != 0 {
                    vm.dom_event_set_flag(event_cell, FLAG_IN_PASSIVE, true)?;
                }
                let callback = vm.get_str(record.get(vm), "2")?;
                let callback = vm.root_native(callback);
                let is_win_onerror = flags & LISTENER_IDL_HANDLER != 0
                    && key == WINDOW_TARGET_KEY
                    && effective_type == "error"
                    && vm.dom_is_error_event(event.get(vm))?;
                let called = if vm.is_callable(callback.get(vm))? {
                    if is_win_onerror {
                        let msg = vm.dom_err_message(event.get(vm))?;
                        let fname = vm.dom_err_filename(event.get(vm))?;
                        let lineno = vm.dom_err_lineno(event.get(vm))?;
                        let colno = vm.dom_err_colno(event.get(vm))?;
                        let err_obj = vm.dom_err_error(event.get(vm))?;
                        vm.call_value(
                            callback.get(vm),
                            current.get(vm),
                            &[msg, fname, lineno, colno, err_obj],
                            CallMode::Call,
                        )
                    } else {
                        vm.call_value(
                            callback.get(vm),
                            current.get(vm),
                            &[event.get(vm)],
                            CallMode::Call,
                        )
                    }
                } else {
                    match vm.get_str(callback.get(vm), "handleEvent") {
                        Ok(method) if vm.is_callable(method)? => {
                            let method = vm.root_native(method);
                            vm.call_value(
                                method.get(vm),
                                callback.get(vm),
                                &[event.get(vm)],
                                CallMode::Call,
                            )
                        }
                        Err(Fail::Throw(value)) => {
                            vm.dom_record_listener_error(value)?;
                            Ok(Val::undef())
                        }
                        Err(fail) => return Err(fail),
                        Ok(_) => {
                            // Spec: WHATWG DOM §2.9 inner invoke step 13, "call a user
                            // object's operation": a non-callable `handleEvent` is a
                            // TypeError reported for the callback's realm, not a throw
                            // into the dispatcher.
                            let fail = vm.type_error("The provided value is not a function");
                            match fail {
                                Fail::Throw(value) => {
                                    vm.dom_record_listener_error(value)?;
                                    Ok(Val::undef())
                                }
                                fail => return Err(fail),
                            }
                        }
                    }
                };
                let event_cell = vm.dom_event_argument(event.get(vm))?;
                let in_passive = vm.dom_event_flag(event_cell, FLAG_IN_PASSIVE)?;
                vm.dom_event_set_flag(event_cell, FLAG_IN_PASSIVE, false)?;
                match called {
                    Ok(value) => {
                        if flags & LISTENER_IDL_HANDLER != 0 && !in_passive {
                            let should_cancel = if key == WINDOW_TARGET_KEY && type_name == "error"
                            {
                                vm.as_bool(value) == Some(true)
                            } else {
                                vm.as_bool(value) == Some(false)
                            };
                            if should_cancel && vm.dom_event_flag(event_cell, FLAG_CANCELABLE)? {
                                vm.dom_event_set_flag(event_cell, FLAG_DEFAULT_PREVENTED, true)?;
                            }
                        }
                    }
                    Err(Fail::Throw(value)) => vm.dom_record_listener_error(value)?,
                    Err(fail) => {
                        if rewrote_type && let Ok(ec) = vm.dom_event_argument(event.get(vm)) {
                            let _ = vm.scope.mutate_cell(ec, |c, _| c.assign_text(type_name));
                        }
                        return Err(fail);
                    }
                }
            }
            if rewrote_type {
                let ec = vm.dom_event_argument(event.get(vm))?;
                vm.scope
                    .mutate_cell(ec, |c, _| c.assign_text(type_name))
                    .map_err(fail_gc)?;
            }
            Ok(())
        })
    }

    fn dom_is_error_event(&mut self, event: Val<'gc>) -> Result<bool, Fail<'gc>> {
        let Ok(err_proto) = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_ERROR_EVENT_PROTO_ROOT)
        else {
            return Ok(false);
        };
        let mut cur = event.cell;
        while let Some(c) = cur {
            if c == err_proto {
                return Ok(true);
            }
            cur = self
                .scope
                .read_field(c, |cell| cell.proto())
                .map_err(fail_gc)?;
        }
        Ok(false)
    }

    /// Records a listener exception as data and reports it via `ErrorEvent("error")` on `Window`.
    ///
    /// The realm has no global `error` handler in this tier, so the most
    /// recent value is retained at `web.dom.lastError[0]`. This is the same
    /// choice `ae_dom::DispatchOutcome` makes for listener effects: an
    /// invocation is recorded, not rethrown into the dispatcher.
    pub(super) fn dom_record_listener_error(&mut self, value: Val<'gc>) -> Result<(), Fail<'gc>> {
        self.listener_errors += 1;
        if self.is_stack_overflow_value(value) {
            self.idb.cut = true;
        }
        let _ = self.dom_report_error(value)?;
        Ok(())
    }

    /// Reports `value` via `ErrorEvent("error")` on `Window`, returning `true`
    /// when default error reporting was not canceled by `preventDefault()`.
    pub(in crate::exec) fn dom_report_error(&mut self, value: Val<'gc>) -> Result<bool, Fail<'gc>> {
        let mut uncanceled = true;
        self.with_native_roots(|vm| {
            let val_root = vm.root_native(value);
            if let Ok(root) = vm
                .scope
                .handle_from_named_root::<JsCell>(DOM_LAST_ERROR_ROOT)
            {
                vm.set_str(Val::from_cell(root), "0", val_root.get(vm), true)?;
            }
            let Ok(cache) = vm.dom_cache_value() else {
                return Ok(());
            };
            let cache_root = vm.root_native(cache);
            let reporting = vm.get_str(cache_root.get(vm), "\0reportingError")?;
            if vm.as_bool(reporting) == Some(true) {
                return Ok(());
            }
            vm.set_str(
                cache_root.get(vm),
                "\0reportingError",
                Val::bool(true),
                true,
            )?;
            let report_res = (|| -> Result<(), Fail<'gc>> {
                let Ok(proto) = vm
                    .scope
                    .handle_from_named_root::<JsCell>(DOM_ERROR_EVENT_PROTO_ROOT)
                else {
                    return Ok(());
                };
                let time_stamp = vm.dom_event_next_time_stamp()?;
                let cell = vm.alloc_with(|token| {
                    let mut obj = JsCell::blank(KIND_DOM_EVENT);
                    obj.set_proto(token.field(proto));
                    obj.set_primitive_id(FLAG_INITIALIZED | FLAG_TRUSTED | FLAG_CANCELABLE);
                    obj.assign_text("error");
                    obj.set_number(time_stamp);
                    obj
                })?;
                let err_ev = Val::from_cell(cell);
                let err_ev_root = vm.root_native(err_ev);
                vm.dom_event_attach_own_is_trusted(err_ev_root.get(vm))?;
                let msg_text = if vm.is_object(val_root.get(vm))? {
                    let m = vm.get_str(val_root.get(vm), "message")?;
                    if vm.is_undefined(m) {
                        "Uncaught Error".to_owned()
                    } else {
                        vm.to_string(m)
                            .unwrap_or_else(|_| "Uncaught Error".to_owned())
                    }
                } else {
                    vm.to_string(val_root.get(vm))
                        .unwrap_or_else(|_| "Uncaught Error".to_owned())
                };
                let msg_val = vm.new_string(&msg_text)?;
                let empty_val = vm.new_string("")?;
                let cell = vm.dom_event_argument(err_ev_root.get(vm))?;
                vm.dom_ui_store(cell, H_MESSAGE, msg_val)?;
                vm.dom_ui_store(cell, H_FILENAME, empty_val)?;
                vm.dom_ui_store(cell, H_LINENO, Val::number(0.0))?;
                vm.dom_ui_store(cell, H_COLNO, Val::number(0.0))?;
                vm.dom_ui_store(cell, H_ERROR, val_root.get(vm))?;
                if let Ok(not_canceled) = vm.dom_dispatch_path_host_trusted(
                    err_ev_root.get(vm),
                    &[WINDOW_TARGET_KEY.to_owned()],
                ) {
                    uncanceled = vm.as_bool(not_canceled) != Some(false);
                }
                Ok(())
            })();
            let _ = vm.set_str(
                cache_root.get(vm),
                "\0reportingError",
                Val::bool(false),
                true,
            );
            let _ = report_res;
            Ok(())
        })?;
        Ok(uncanceled)
    }

    /// The hidden map of compiled `on<type>` content attributes.
    ///
    /// Spec: WHATWG HTML §8.1.8.1. The map belongs to the realm and roots every
    /// compiled handler, exactly as the listener registry roots every callback,
    /// because an event handler lives as long as the document does.
    pub(super) fn dom_event_handler_cache(&mut self) -> Result<Val<'gc>, Fail<'gc>> {
        let root = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_EVENT_HANDLER_ROOT)
            .map_err(fail_gc)?;
        Ok(Val::from_cell(root))
    }

    /// The cache key for one `(element, event type)` handler.
    ///
    /// Handles are host identities that already carry a generation (`ae-dom`
    /// packs a node slot's generation into the handle), so a re-parsed document
    /// addresses fresh entries instead of reusing a stale one. The entry also
    /// keeps its source text and is revalidated against the attribute on every
    /// dispatch, so a host that recycles a handle still recompiles rather than
    /// running a function compiled from another value.
    pub(super) fn dom_event_handler_key(handle: u64, type_name: &str) -> String {
        format!("h{handle}:{type_name}")
    }

    /// Whether `type_name` can appear in an attribute name.
    ///
    /// An attribute lookup with a name the host rejects would make a dispatch
    /// throw, so a custom event type that cannot name an attribute simply has no
    /// content attribute handler. Event types are case-sensitive
    /// (WHATWG DOM §2.2), and every standard type is ASCII alphanumeric.
    pub(super) fn dom_event_handler_type_is_attributable(type_name: &str) -> bool {
        !type_name.is_empty()
            && type_name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
    }

    /// Drops the compiled handler for the content attribute `attr_name` on
    /// `handle`.
    ///
    /// Spec: WHATWG HTML §8.1.8.1. Called by every attribute write that can
    /// replace an `on<type>` value (`setAttribute`, `removeAttribute`, and their
    /// namespace-aware forms); `attr_name` is already ASCII-lowercased for an
    /// HTML element. The lazy source check in
    /// [`Self::dom_event_handler_content`] is the backstop for writes that do
    /// not route through those natives (an `Attr.value` write, `setAttributeNode`,
    /// or a host mutation).
    pub(crate) fn dom_event_handler_invalidate(
        &mut self,
        handle: u64,
        attr_name: &str,
    ) -> Result<(), Fail<'gc>> {
        let Some(type_name) = attr_name.strip_prefix("on") else {
            return Ok(());
        };
        if !Self::dom_event_handler_type_is_attributable(type_name) {
            return Ok(());
        }
        let cache = self.dom_event_handler_cache()?;
        let key = Self::dom_event_handler_key(handle, type_name);
        self.set_str(cache, &key, Val::undef(), true)?;
        self.dom_clear_idl_handler_override(&handle.to_string(), type_name)
    }
}
