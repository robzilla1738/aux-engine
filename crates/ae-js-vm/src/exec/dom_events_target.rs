//! Author-created `EventTarget` and the legacy `Document.createEvent` surface.
//!
//! Spec: WHATWG DOM §2.7 (`EventTarget`), §2.9 (`dispatchEvent`), §4.5
//! (`Document.createEvent`), and §2.2 (`initEvent`). A constructed `EventTarget`
//! participates in no tree, so its dispatch path is a single entry and every
//! listener runs at `AT_TARGET`; the shared dispatch engine in
//! [`super::dom_event`] must resolve its registry key without a host handle.
//!
//! The listener registry is keyed by an opaque string: decimal host handles for
//! nodes, `window` for the realm global, and `t` plus a realm-local id for an
//! author-created target. The target object itself is stored on the hidden DOM
//! cache under that same key, so `event.target`, `event.currentTarget`, and
//! `composedPath()` return the identical JavaScript object.

use ae_gc::Gc;

use super::exec_run::fail_gc;
use super::web_platform::KEY_SCREEN_ORIENTATION;
use super::window_event::WINDOW_TARGET_KEY;
use super::{Fail, Interp, Val, host};
use crate::cell::{JsCell, KIND_DOM_EVENT, KIND_DOM_EVENT_TARGET, KIND_DOM_NODE};
use crate::native::{
    DOM_ANIMATION_EVENT_PROTO_ROOT, DOM_BEFORE_UNLOAD_PROTO_ROOT, DOM_CACHE_ROOT,
    DOM_COMPOSITION_EVENT_PROTO_ROOT, DOM_CUSTOM_EVENT_PROTO_ROOT, DOM_DEVICE_MOTION_PROTO_ROOT,
    DOM_DEVICE_ORIENTATION_PROTO_ROOT, DOM_DRAG_EVENT_PROTO_ROOT, DOM_ERROR_EVENT_PROTO_ROOT,
    DOM_EVENT_PROTO_ROOT, DOM_EVENT_TARGET_PROTO_ROOT, DOM_FOCUS_EVENT_PROTO_ROOT,
    DOM_HASH_CHANGE_PROTO_ROOT, DOM_INPUT_EVENT_PROTO_ROOT, DOM_KEYBOARD_EVENT_PROTO_ROOT,
    DOM_MESSAGE_EVENT_PROTO_ROOT, DOM_MOUSE_EVENT_PROTO_ROOT, DOM_STORAGE_EVENT_PROTO_ROOT,
    DOM_TEXT_EVENT_PROTO_ROOT, DOM_TRANSITION_EVENT_PROTO_ROOT, DOM_UI_EVENT_PROTO_ROOT,
    PERF_OBJECT_ROOT, apply_new_target,
};

/// Walls the EventTarget id space before the u64 counter overflows.
const EVENT_TARGET_NEXT_ID: &str = "eventTarget.nextId";
/// Listener-registry key of the realm's single `Performance` object.
pub(crate) const PERF_TARGET_KEY: &str = "perf";

/// Whether a listener-registry key names an author-created `EventTarget`,
/// `Performance`, or `ScreenOrientation`.
pub(crate) fn dom_key_is_event_target(key: &str) -> bool {
    key == PERF_TARGET_KEY
        || key == KEY_SCREEN_ORIENTATION
        || key
            .strip_prefix('t')
            .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|byte| byte.is_ascii_digit()))
}

impl<'gc> Interp<'gc> {
    /// The hidden DOM cache object that owns wrapper identity and secret slots.
    pub(crate) fn dom_cache_value(&mut self) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_CACHE_ROOT)
            .map_err(fail_gc)?;
        Ok(Val::from_cell(cell))
    }

    /// Resolves one listener-registry key to the object it denotes.
    pub(crate) fn dom_event_key_value(&mut self, key: &str) -> Result<Option<Val<'gc>>, Fail<'gc>> {
        if key.is_empty() {
            return Ok(None);
        }
        if key == WINDOW_TARGET_KEY {
            return self.window_object().map(Some);
        }
        if key == PERF_TARGET_KEY {
            let perf = self
                .scope
                .handle_from_named_root::<JsCell>(PERF_OBJECT_ROOT)
                .map_err(fail_gc)?;
            return Ok(Some(Val::from_cell(perf)));
        }
        if dom_key_is_event_target(key) {
            let cache = self.dom_cache_value()?;
            let target = self.get_str(cache, key)?;
            if target.cell.is_none() {
                return Err(host("DOM event holds a dangling EventTarget"));
            }
            return Ok(Some(target));
        }
        let handle = key
            .parse::<u64>()
            .map_err(|_| host("DOM event holds a corrupt handle"))?;
        if self
            .dom_host_call(|host| host.shadow_root_info(handle))?
            .is_some()
        {
            self.dom_shadow_wrap(handle).map(Some)
        } else {
            self.dom_wrap(handle).map(Some)
        }
    }

    /// `new EventTarget()` (WHATWG DOM §2.7).
    pub(crate) fn dom_event_target_constructor(
        &mut self,
        new_target: Val<'gc>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !construct {
            return Err(self.type_error("Constructor EventTarget requires 'new'"));
        }
        let proto = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_EVENT_TARGET_PROTO_ROOT)
            .map_err(fail_gc)?;
        let cell = self.alloc_with(|token| {
            let mut object = JsCell::blank(KIND_DOM_EVENT_TARGET);
            object.proto = token.field(proto);
            object
        })?;
        let target = apply_new_target(self, Val::from_cell(cell), new_target)?;
        let key = self.dom_event_target_allocate_key()?;
        self.scope
            .mutate_cell(cell, |object, _| object.text.clone_from(&key))
            .map_err(fail_gc)?;
        let cache = self.dom_cache_value()?;
        self.set_str(cache, &key, target, true)?;
        Ok(target)
    }

    /// Reserves a fresh `t<id>` registry key and stores it on the hidden cache.
    pub(super) fn dom_event_target_allocate_key(&mut self) -> Result<String, Fail<'gc>> {
        let cache = self.dom_cache_value()?;
        let raw = self.get_str(cache, EVENT_TARGET_NEXT_ID)?;
        let next = self
            .primitive_string(raw)?
            .and_then(|text| text.parse::<u64>().ok())
            .unwrap_or(0);
        let following = next
            .checked_add(1)
            .ok_or_else(|| host("EventTarget id space exhausted"))?;
        let stored = self.new_string(&following.to_string())?;
        self.set_str(cache, EVENT_TARGET_NEXT_ID, stored, true)?;
        Ok(format!("t{next}"))
    }

    /// The receiver as an `EventTarget` cell, with the Web IDL brand check.
    fn dom_event_target_cell(&mut self, this: Val<'gc>) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.kind(cell)? != KIND_DOM_EVENT_TARGET {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(cell)
    }

    /// The registry key stored on an `EventTarget` cell.
    fn dom_event_target_registry_key(
        &mut self,
        cell: Gc<'gc, JsCell>,
    ) -> Result<String, Fail<'gc>> {
        Ok(self.scope.get(cell).map_err(fail_gc)?.text.clone())
    }

    /// `new FileReader()` (W3C File API §6): inherits `EventTarget.prototype`.
    pub(crate) fn dom_file_reader_constructor(
        &mut self,
        new_target: Val<'gc>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !construct {
            return Err(self.type_error("Constructor FileReader requires 'new'"));
        }
        let cache = self.dom_cache_value()?;
        let default_proto = self
            .get_str(cache, "fileReader.proto")?
            .cell
            .ok_or_else(|| host("FileReader lost its prototype"))?;
        let cell = self.alloc_with(|token| {
            let mut object = JsCell::blank(KIND_DOM_EVENT_TARGET);
            object.proto = token.field(default_proto);
            object
        })?;
        let target = apply_new_target(self, Val::from_cell(cell), new_target)?;
        let key = self.dom_event_target_allocate_key()?;
        self.scope
            .mutate_cell(cell, |object, _| object.text.clone_from(&key))
            .map_err(fail_gc)?;
        let cache = self.dom_cache_value()?;
        self.set_str(cache, &key, target, true)?;
        Ok(target)
    }

    fn dom_is_performance_object(&mut self, this: Val<'gc>) -> Result<bool, Fail<'gc>> {
        let Ok(perf) = self
            .scope
            .handle_from_named_root::<JsCell>(PERF_OBJECT_ROOT)
        else {
            return Ok(false);
        };
        self.same_value(this, Val::from_cell(perf))
    }

    /// `EventTarget.prototype.addEventListener(type, callback, options)`.
    pub(crate) fn dom_event_target_add_listener(
        &mut self,
        this: Val<'gc>,
        type_arg: Val<'gc>,
        callback: Val<'gc>,
        options: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let global = self.window_object()?;
        if self.is_nullish(this) || self.same_value(this, global)? {
            return self.window_add_listener(this, type_arg, callback, options, arg_count);
        }
        if let Some(cell) = this.cell
            && self.kind(cell)? == KIND_DOM_NODE
        {
            return self.dom_add_listener(this, type_arg, callback, options, arg_count);
        }
        if self.abort_value_is_signal(this)? {
            return self.abort_add_listener(this, type_arg, callback, options, arg_count);
        }
        if self.dom_is_performance_object(this)? {
            if arg_count < 2 {
                return Err(self.type_error(&format!(
                    "2 arguments required, but only {arg_count} present"
                )));
            }
            return self.dom_add_listener_for(PERF_TARGET_KEY, false, type_arg, callback, options);
        }
        if let Some(key) = self.mql_event_target_key(this)? {
            if arg_count < 2 {
                return Err(self.type_error(&format!(
                    "2 arguments required, but only {arg_count} present"
                )));
            }
            return self.dom_add_listener_for(&key, false, type_arg, callback, options);
        }
        if arg_count < 2 {
            return Err(self.type_error(&format!(
                "2 arguments required, but only {arg_count} present"
            )));
        }
        let cell = self.dom_event_target_cell(this)?;
        let key = self.dom_event_target_registry_key(cell)?;
        self.dom_add_listener_for(&key, false, type_arg, callback, options)
    }

    /// `EventTarget.prototype.removeEventListener(type, callback, options)`.
    pub(crate) fn dom_event_target_remove_listener(
        &mut self,
        this: Val<'gc>,
        type_arg: Val<'gc>,
        callback: Val<'gc>,
        options: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let global = self.window_object()?;
        if self.is_nullish(this) || self.same_value(this, global)? {
            return self.window_remove_listener(this, type_arg, callback, options, arg_count);
        }
        if let Some(cell) = this.cell
            && self.kind(cell)? == KIND_DOM_NODE
        {
            return self.dom_remove_listener(this, type_arg, callback, options, arg_count);
        }
        if self.abort_value_is_signal(this)? {
            return self.abort_remove_listener(this, type_arg, callback, options, arg_count);
        }
        if self.dom_is_performance_object(this)? {
            if arg_count < 2 {
                return Err(self.type_error(&format!(
                    "2 arguments required, but only {arg_count} present"
                )));
            }
            return self.dom_remove_listener_for(PERF_TARGET_KEY, type_arg, callback, options);
        }
        if let Some(key) = self.mql_event_target_key(this)? {
            if arg_count < 2 {
                return Err(self.type_error(&format!(
                    "2 arguments required, but only {arg_count} present"
                )));
            }
            return self.dom_remove_listener_for(&key, type_arg, callback, options);
        }
        if arg_count < 2 {
            return Err(self.type_error(&format!(
                "2 arguments required, but only {arg_count} present"
            )));
        }
        let cell = self.dom_event_target_cell(this)?;
        let key = self.dom_event_target_registry_key(cell)?;
        self.dom_remove_listener_for(&key, type_arg, callback, options)
    }

    /// `EventTarget.prototype.dispatchEvent(event)`.
    pub(crate) fn dom_event_target_dispatch_event(
        &mut self,
        this: Val<'gc>,
        event: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let global = self.window_object()?;
        if self.is_nullish(this) || self.same_value(this, global)? {
            return self.window_dispatch_event(this, event, arg_count);
        }
        if let Some(cell) = this.cell
            && self.kind(cell)? == KIND_DOM_NODE
        {
            return self.dom_dispatch_event(this, event, arg_count);
        }
        if self.abort_value_is_signal(this)? {
            return self.abort_dispatch_event(this, event, arg_count);
        }
        if self.dom_is_performance_object(this)? {
            if arg_count == 0 {
                return Err(self.type_error("1 argument required, but only 0 present"));
            }
            return self.dom_dispatch_path(event, &[PERF_TARGET_KEY.to_owned()]);
        }
        if let Some(key) = self.mql_event_target_key(this)? {
            if arg_count == 0 {
                return Err(self.type_error("1 argument required, but only 0 present"));
            }
            return self.dom_dispatch_path(event, &[key]);
        }
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        let cell = self.dom_event_target_cell(this)?;
        let key = self.dom_event_target_registry_key(cell)?;
        self.dom_dispatch_path(event, &[key])
    }

    /// `Document.createEvent(interface)` (WHATWG DOM §4.5, legacy).
    ///
    /// The returned event has the initialized flag unset, so `dispatchEvent`
    /// throws `InvalidStateError` until `initEvent` runs. Only the interface
    /// names this tier implements are accepted; everything else is a
    /// `NotSupportedError` rather than a fabricated event.
    pub(crate) fn dom_document_create_event(
        &mut self,
        this: Val<'gc>,
        interface: Val<'gc>,
        arg_count: usize,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.dom_document_handle(this)?;
        if arg_count == 0 {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        let name = self.to_string(interface)?.to_ascii_lowercase();
        // Spec: WHATWG DOM §4.5 `createEvent` table. `WheelEvent` stays a
        // `NotSupportedError` even though the constructor exists, and unknown
        // names (including `TouchEvent` without the legacy-touch opt-in) are
        // rejected rather than fabricated.
        let (proto_root, custom) = match name.as_str() {
            "event" | "events" | "htmlevents" | "svgevents" => (DOM_EVENT_PROTO_ROOT, false),
            "customevent" => (DOM_CUSTOM_EVENT_PROTO_ROOT, true),
            "uievent" | "uievents" => (DOM_UI_EVENT_PROTO_ROOT, false),
            "mouseevent" | "mouseevents" => (DOM_MOUSE_EVENT_PROTO_ROOT, false),
            "keyboardevent" => (DOM_KEYBOARD_EVENT_PROTO_ROOT, false),
            "focusevent" => (DOM_FOCUS_EVENT_PROTO_ROOT, false),
            "compositionevent" => (DOM_COMPOSITION_EVENT_PROTO_ROOT, false),
            "inputevent" => (DOM_INPUT_EVENT_PROTO_ROOT, false),
            "errorevent" => (DOM_ERROR_EVENT_PROTO_ROOT, false),
            // `TouchEvent` stays a `NotSupportedError` here: this realm does
            // not expose legacy touch event APIs (`'ontouchstart' in
            // document` is false), which `Document-createEvent-touchevent`
            // pins. The `TouchEvent` constructor itself still exists for
            // `new TouchEvent(type)` synthetic events.
            "beforeunloadevent" => (DOM_BEFORE_UNLOAD_PROTO_ROOT, false),
            "hashchangeevent" => (DOM_HASH_CHANGE_PROTO_ROOT, false),
            "messageevent" => (DOM_MESSAGE_EVENT_PROTO_ROOT, false),
            "storageevent" => (DOM_STORAGE_EVENT_PROTO_ROOT, false),
            "deviceorientationevent" => (DOM_DEVICE_ORIENTATION_PROTO_ROOT, false),
            "devicemotionevent" => (DOM_DEVICE_MOTION_PROTO_ROOT, false),
            "textevent" => (DOM_TEXT_EVENT_PROTO_ROOT, false),
            "dragevent" => (DOM_DRAG_EVENT_PROTO_ROOT, false),
            "animationevent" => (DOM_ANIMATION_EVENT_PROTO_ROOT, false),
            "transitionevent" => (DOM_TRANSITION_EVENT_PROTO_ROOT, false),
            _ => {
                return Err(self.dom_exception(
                    "NotSupportedError",
                    "The provided interface is not supported",
                ));
            }
        };
        let proto = self
            .scope
            .handle_from_named_root::<JsCell>(proto_root)
            .map_err(fail_gc)?;
        let cell = self.alloc_with(|token| {
            let mut object = JsCell::blank(KIND_DOM_EVENT);
            object.proto = token.field(proto);
            object
        })?;
        if custom {
            self.dom_event_set_detail(cell, Val::null())?;
        }
        let event = Val::from_cell(cell);
        self.dom_event_attach_own_is_trusted(event)?;
        Ok(event)
    }
}
