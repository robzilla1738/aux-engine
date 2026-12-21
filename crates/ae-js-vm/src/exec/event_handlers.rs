//! `GlobalEventHandlers`, `WindowEventHandlers`, and the `Image` constructor.
//!
//! Spec: WHATWG HTML §8.1.7.1 (event handler IDL attributes, activation, and
//! deactivation), §8.1.7.2 (`GlobalEventHandlers` and `WindowEventHandlers`
//! mixins), §7.4.1 (`HTMLBodyElement` and `HTMLFrameSetElement` forwarding to
//! `Window`), and §4.8.4 (`new Image(width, height)`).
//!
//! An IDL `on<type>` attribute shares the realm's `DOM_LISTENERS_ROOT` array
//! with `addEventListener`, using [`LISTENER_IDL_HANDLER`] on its record:
//!
//! - First assignment of a callable (or reading a present content attribute)
//!   *activates* the event handler by appending a bubble-phase listener record
//!   at the current end of the target's listener list.
//! - Re-assigning another callable updates the active record's callback slot in
//!   place, preserving its registration-order position relative to surrounding
//!   `addEventListener` registrations (WHATWG HTML §8.1.7.1).
//! - Assigning `null` or any non-callable object/primitive *deactivates* the
//!   handler by marking its record `LISTENER_REMOVED`, so a subsequent callable
//!   assignment appends at the new tail of the listener list.

use ae_gc::{Gc, GcError, GcScope};

use super::dom_event::{LISTENER_IDL_HANDLER, LISTENER_REMOVED, RECORD_FLAGS_SLOT};
use super::exec_run::fail_gc;
use super::window_event::WINDOW_TARGET_KEY;
use super::{Fail, Interp, Val, host};
use crate::cell::{JsCell, KIND_DOM_NODE};
use crate::native::{
    DOM_EVENT_HANDLER_ROOT, DOM_HTML_IMAGE_PROTO_ROOT, DOM_HTML_OPTION_PROTO_ROOT,
    DOM_LISTENERS_ROOT, SYM_TO_STRING_TAG, apply_new_target, def_enumerable_accessor_pair, def_gc,
    def_gc_key, make_fn,
};

// Reserve contiguous ID ranges after Fetch and below Temporal (4096).
const N_GLOBAL_HANDLER_GET_BASE: u32 = 3700;
const N_GLOBAL_HANDLER_SET_BASE: u32 =
    N_GLOBAL_HANDLER_GET_BASE + GLOBAL_EVENT_HANDLERS.len() as u32;
const N_WINDOW_ONLY_HANDLER_GET_BASE: u32 =
    N_GLOBAL_HANDLER_SET_BASE + GLOBAL_EVENT_HANDLERS.len() as u32;
const N_WINDOW_ONLY_HANDLER_SET_BASE: u32 =
    N_WINDOW_ONLY_HANDLER_GET_BASE + WINDOW_EVENT_HANDLERS.len() as u32;
const N_HTML_IMAGE_CTOR: u32 = N_WINDOW_ONLY_HANDLER_SET_BASE + WINDOW_EVENT_HANDLERS.len() as u32;
const N_HTML_OPTION_CTOR: u32 = N_HTML_IMAGE_CTOR + 1;
const _: () = assert!(N_HTML_OPTION_CTOR < crate::temporal::N_TEMPORAL_BASE);

const HTML_NAMESPACE_URI: &str = "http://www.w3.org/1999/xhtml";
const NODE_TYPE_ELEMENT: u16 = 1;
const NODE_TYPE_DOCUMENT: u16 = 9;
const NODE_TYPE_DOCUMENT_FRAGMENT: u16 = 11;

/// Standard `GlobalEventHandlers` IDL attributes (WHATWG HTML §8.1.7.2).
pub(crate) const GLOBAL_EVENT_HANDLERS: &[&str] = &[
    "onabort",
    "onanimationcancel",
    "onanimationend",
    "onanimationiteration",
    "onanimationstart",
    "onauxclick",
    "onbeforeinput",
    "onbeforematch",
    "onbeforetoggle",
    "onblur",
    "oncancel",
    "oncanplay",
    "oncanplaythrough",
    "onchange",
    "onclick",
    "onclose",
    "oncommand",
    "oncontextlost",
    "oncontextmenu",
    "oncontextrestored",
    "oncopy",
    "oncuechange",
    "oncut",
    "ondblclick",
    "ondrag",
    "ondragend",
    "ondragenter",
    "ondragleave",
    "ondragover",
    "ondragstart",
    "ondrop",
    "ondurationchange",
    "onemptied",
    "onended",
    "onerror",
    "onfocus",
    "onfocusin",
    "onfocusout",
    "onformdata",
    "ongotpointercapture",
    "oninput",
    "oninvalid",
    "onkeydown",
    "onkeypress",
    "onkeyup",
    "onload",
    "onloadeddata",
    "onloadedmetadata",
    "onloadstart",
    "onlostpointercapture",
    "onmousedown",
    "onmouseenter",
    "onmouseleave",
    "onmousemove",
    "onmouseout",
    "onmouseover",
    "onmouseup",
    "onpaste",
    "onpause",
    "onplay",
    "onplaying",
    "onpointercancel",
    "onpointerdown",
    "onpointerenter",
    "onpointerleave",
    "onpointermove",
    "onpointerout",
    "onpointerover",
    "onpointerup",
    "onprogress",
    "onratechange",
    "onreset",
    "onresize",
    "onscroll",
    "onscrollend",
    "onsecuritypolicyviolation",
    "onseeked",
    "onseeking",
    "onselect",
    "onselectionchange",
    "onselectstart",
    "onslotchange",
    "onstalled",
    "onsubmit",
    "onsuspend",
    "ontimeupdate",
    "ontoggle",
    "ontouchcancel",
    "ontouchend",
    "ontouchmove",
    "ontouchstart",
    "ontransitioncancel",
    "ontransitionend",
    "ontransitionrun",
    "ontransitionstart",
    "onvolumechange",
    "onwaiting",
    "onwebkitanimationend",
    "onwebkitanimationiteration",
    "onwebkitanimationstart",
    "onwebkittransitionend",
    "onwheel",
];

/// Maps an IDL/content handler attribute name (`on...`) to its canonical event
/// type, preserving camelCase for legacy `onwebkit*` handlers (WHATWG HTML §8.1.7.2).
pub(crate) fn handler_attr_to_event_type(attr_name: &str) -> &str {
    match attr_name {
        "onwebkitanimationend" => "webkitAnimationEnd",
        "onwebkitanimationiteration" => "webkitAnimationIteration",
        "onwebkitanimationstart" => "webkitAnimationStart",
        "onwebkittransitionend" => "webkitTransitionEnd",
        _ => attr_name.strip_prefix("on").unwrap_or(attr_name),
    }
}

/// Standard `WindowEventHandlers` IDL attributes (WHATWG HTML §8.1.7.2).
///
/// Exposed on `Window`, `HTMLBodyElement.prototype`, and
/// `HTMLFrameSetElement.prototype`, always targeting the `Window` object.
pub(crate) const WINDOW_EVENT_HANDLERS: &[&str] = &[
    "onafterprint",
    "onbeforeprint",
    "onbeforeunload",
    "onhashchange",
    "onlanguagechange",
    "onmessage",
    "onmessageerror",
    "onoffline",
    "ononline",
    "onpagehide",
    "onpagereveal",
    "onpageshow",
    "onpageswap",
    "onpopstate",
    "onrejectionhandled",
    "onstorage",
    "onunhandledrejection",
    "onunload",
];

/// Window-reflecting `GlobalEventHandlers` on `HTMLBodyElement` and
/// `HTMLFrameSetElement` (WHATWG HTML §7.4.1).
const WINDOW_REFLECTED_GLOBAL_HANDLERS: &[&str] = &[
    "onblur", "onerror", "onfocus", "onload", "onscroll", "onresize",
];

/// Whether `id` belongs to this module.
pub(crate) fn owns(id: u32) -> bool {
    (N_GLOBAL_HANDLER_GET_BASE..=N_HTML_OPTION_CTOR).contains(&id)
}

/// Dispatches natives owned by this module.
pub(crate) fn call<'gc>(
    vm: &mut Interp<'gc>,
    id: u32,
    this: Val<'gc>,
    args: &[Val<'gc>],
    new_target: Val<'gc>,
    construct: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    let arg0 = args.first().copied().unwrap_or_else(Val::undef);
    let global_count = GLOBAL_EVENT_HANDLERS.len() as u32;
    let win_count = WINDOW_EVENT_HANDLERS.len() as u32;
    if (N_GLOBAL_HANDLER_GET_BASE..N_GLOBAL_HANDLER_GET_BASE + global_count).contains(&id) {
        let idx = (id - N_GLOBAL_HANDLER_GET_BASE) as usize;
        return vm.idl_global_handler_get(this, GLOBAL_EVENT_HANDLERS[idx]);
    }
    if (N_GLOBAL_HANDLER_SET_BASE..N_GLOBAL_HANDLER_SET_BASE + global_count).contains(&id) {
        let idx = (id - N_GLOBAL_HANDLER_SET_BASE) as usize;
        return vm.idl_global_handler_set(this, GLOBAL_EVENT_HANDLERS[idx], arg0);
    }
    if (N_WINDOW_ONLY_HANDLER_GET_BASE..N_WINDOW_ONLY_HANDLER_GET_BASE + win_count).contains(&id) {
        let idx = (id - N_WINDOW_ONLY_HANDLER_GET_BASE) as usize;
        return vm.idl_window_handler_get(this, WINDOW_EVENT_HANDLERS[idx]);
    }
    if (N_WINDOW_ONLY_HANDLER_SET_BASE..N_WINDOW_ONLY_HANDLER_SET_BASE + win_count).contains(&id) {
        let idx = (id - N_WINDOW_ONLY_HANDLER_SET_BASE) as usize;
        return vm.idl_window_handler_set(this, WINDOW_EVENT_HANDLERS[idx], arg0);
    }
    if id == N_HTML_IMAGE_CTOR {
        return vm.html_image_constructor(args, new_target, construct);
    }
    if id == N_HTML_OPTION_CTOR {
        return vm.html_option_constructor(args, new_target, construct);
    }
    Err(host(format!("unknown event_handlers native {id}")))
}

/// Installs `GlobalEventHandlers`, `WindowEventHandlers`, and `Image` onto the
/// DOM prototypes and realm global.
///
/// Spec: WHATWG HTML §8.1.7.2, §7.4.1, and §4.8.4.
#[allow(clippy::too_many_arguments)]
pub(crate) fn install<'gc>(
    scope: &mut GcScope<'gc>,
    global: Gc<'gc, JsCell>,
    html_element_proto: Gc<'gc, JsCell>,
    document_proto: Gc<'gc, JsCell>,
    shadow_root_proto: Gc<'gc, JsCell>,
    body_proto: Option<Gc<'gc, JsCell>>,
    frameset_proto: Option<Gc<'gc, JsCell>>,
    image_proto: Option<Gc<'gc, JsCell>>,
    _image_ctor_proto: Option<Gc<'gc, JsCell>>,
    option_proto: Gc<'gc, JsCell>,
    _option_ctor_proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
) -> Result<(), GcError> {
    for (index, &attr_name) in GLOBAL_EVENT_HANDLERS.iter().enumerate() {
        let getter = make_fn(
            scope,
            &format!("get {attr_name}"),
            0,
            N_GLOBAL_HANDLER_GET_BASE + index as u32,
            function_proto,
            false,
        )?;
        let setter = make_fn(
            scope,
            &format!("set {attr_name}"),
            1,
            N_GLOBAL_HANDLER_SET_BASE + index as u32,
            function_proto,
            false,
        )?;
        def_enumerable_accessor_pair(
            scope,
            html_element_proto,
            attr_name,
            Some(getter),
            Some(setter),
        )?;
        def_enumerable_accessor_pair(scope, document_proto, attr_name, Some(getter), Some(setter))?;
        def_enumerable_accessor_pair(
            scope,
            shadow_root_proto,
            attr_name,
            Some(getter),
            Some(setter),
        )?;
        // Keep the existing 6 window-linked accessors on `global` untouched so
        // `Body-FrameSet-Event-Handlers` sees identical descriptor functions on
        // `window` and `HTMLBodyElement.prototype`.
        if !WINDOW_REFLECTED_GLOBAL_HANDLERS.contains(&attr_name) {
            def_enumerable_accessor_pair(scope, global, attr_name, Some(getter), Some(setter))?;
        }
    }

    for (index, &attr_name) in WINDOW_EVENT_HANDLERS.iter().enumerate() {
        let getter = make_fn(
            scope,
            &format!("get {attr_name}"),
            0,
            N_WINDOW_ONLY_HANDLER_GET_BASE + index as u32,
            function_proto,
            false,
        )?;
        let setter = make_fn(
            scope,
            &format!("set {attr_name}"),
            1,
            N_WINDOW_ONLY_HANDLER_SET_BASE + index as u32,
            function_proto,
            false,
        )?;
        def_enumerable_accessor_pair(scope, global, attr_name, Some(getter), Some(setter))?;
        if let Some(proto) = body_proto {
            def_enumerable_accessor_pair(scope, proto, attr_name, Some(getter), Some(setter))?;
        }
        if let Some(proto) = frameset_proto {
            def_enumerable_accessor_pair(scope, proto, attr_name, Some(getter), Some(setter))?;
        }
    }

    // WHATWG HTML §4.8.4: `[LegacyFactoryFunction=Image(optional unsigned long width, optional unsigned long height)]`
    if let Some(img_proto) = image_proto {
        let image_ctor = make_fn(scope, "Image", 0, N_HTML_IMAGE_CTOR, function_proto, true)?;
        def_gc(
            scope,
            image_ctor,
            "prototype",
            img_proto,
            false,
            false,
            false,
        )?;
        let tag = scope.alloc_with(|token| {
            let mut cell = JsCell::blank(crate::cell::KIND_STRING);
            cell.extensible = false;
            "HTMLImageElement".clone_into(&mut cell.text);
            cell.proto = token.field(string_proto);
            cell
        })?;
        def_gc_key(
            scope,
            img_proto,
            crate::cell::Key::Sym(SYM_TO_STRING_TAG),
            tag,
            false,
            false,
            true,
        )?;
        def_gc(scope, global, "Image", image_ctor, true, false, true)?;
    }

    // WHATWG HTML §4.10.10: `[LegacyFactoryFunction=Option(optional DOMString text = "",
    // optional DOMString value, optional boolean defaultSelected = false,
    // optional boolean selected = false)]`
    let option_ctor = make_fn(scope, "Option", 0, N_HTML_OPTION_CTOR, function_proto, true)?;
    def_gc(
        scope,
        option_ctor,
        "prototype",
        option_proto,
        false,
        false,
        false,
    )?;
    def_gc(scope, global, "Option", option_ctor, true, false, true)?;

    Ok(())
}

impl<'gc> Interp<'gc> {
    /// Resolves a `GlobalEventHandlers` receiver to `(target_key, Option<element_handle>)`.
    ///
    /// Spec: WHATWG HTML §8.1.7.1 & §8.1.7.2. Valid receivers are `Window`,
    /// `Document`, `ShadowRoot`, or an `HTMLElement` (HTML namespace element).
    fn idl_global_handler_target(
        &mut self,
        this: Val<'gc>,
    ) -> Result<(String, Option<u64>), Fail<'gc>> {
        let global = self.window_object()?;
        if self.is_nullish(this) || self.same_value(this, global)? {
            return Ok((WINDOW_TARGET_KEY.to_owned(), None));
        }
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.kind(cell)? != KIND_DOM_NODE {
            return Err(self.type_error("Illegal invocation"));
        }
        let handle = self.dom_handle(this)?;
        let node_type = self.dom_host_call(|h| h.node_type(handle))?;
        match node_type {
            NODE_TYPE_DOCUMENT => Ok((handle.to_string(), None)),
            NODE_TYPE_DOCUMENT_FRAGMENT => {
                if self
                    .dom_host_call(|h| h.shadow_root_info(handle))?
                    .is_some()
                {
                    Ok((handle.to_string(), None))
                } else {
                    Err(self.type_error("Illegal invocation"))
                }
            }
            NODE_TYPE_ELEMENT => {
                let ns = self.dom_host_call(|h| h.namespace_uri(handle))?;
                if ns.as_deref() == Some(HTML_NAMESPACE_URI) || ns.is_none() {
                    Ok((handle.to_string(), Some(handle)))
                } else {
                    Err(self.type_error("Illegal invocation"))
                }
            }
            _ => Err(self.type_error("Illegal invocation")),
        }
    }

    /// Resolves a `WindowEventHandlers` receiver (`Window`, `HTMLBodyElement`,
    /// or `HTMLFrameSetElement`), returning optional body/frameset handle for
    /// content-attribute fallback.
    fn idl_window_handler_target(&mut self, this: Val<'gc>) -> Result<Option<u64>, Fail<'gc>> {
        let global = self.window_object()?;
        if self.is_nullish(this) || self.same_value(this, global)? {
            return Ok(None);
        }
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.kind(cell)? != KIND_DOM_NODE {
            return Err(self.type_error("Illegal invocation"));
        }
        let handle = self.dom_handle(this)?;
        if self.dom_host_call(|h| h.node_type(handle))? != NODE_TYPE_ELEMENT {
            return Err(self.type_error("Illegal invocation"));
        }
        let local = self.dom_host_call(|h| h.local_name(handle))?;
        let ns = self.dom_host_call(|h| h.namespace_uri(handle))?;
        if ns.as_deref() == Some(HTML_NAMESPACE_URI) && (local == "body" || local == "frameset") {
            Ok(Some(handle))
        } else {
            Err(self.type_error("Illegal invocation"))
        }
    }

    fn idl_override_key(target_key: &str, type_name: &str) -> String {
        format!("idl_set:{target_key}:{type_name}")
    }

    /// Whether an IDL setter explicitly overwrote `(target_key, type_name)`
    /// since the last content-attribute mutation.
    pub(crate) fn dom_idl_handler_overridden(
        &mut self,
        target_key: &str,
        type_name: &str,
    ) -> Result<bool, Fail<'gc>> {
        let Ok(root) = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_EVENT_HANDLER_ROOT)
        else {
            return Ok(false);
        };
        let flag = self.get_str(
            Val::from_cell(root),
            &Self::idl_override_key(target_key, type_name),
        )?;
        Ok(self.as_bool(flag) == Some(true))
    }

    pub(crate) fn dom_clear_idl_handler_override(
        &mut self,
        target_key: &str,
        type_name: &str,
    ) -> Result<(), Fail<'gc>> {
        let Ok(root) = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_EVENT_HANDLER_ROOT)
        else {
            return Ok(());
        };
        self.set_str(
            Val::from_cell(root),
            &Self::idl_override_key(target_key, type_name),
            Val::undef(),
            true,
        )?;
        self.dom_deactivate_idl_handler(target_key, type_name)
    }

    fn dom_mark_idl_handler_overridden(
        &mut self,
        target_key: &str,
        type_name: &str,
    ) -> Result<(), Fail<'gc>> {
        let root = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_EVENT_HANDLER_ROOT)
            .map_err(fail_gc)?;
        self.set_str(
            Val::from_cell(root),
            &Self::idl_override_key(target_key, type_name),
            Val::bool(true),
            true,
        )
    }

    /// Finds the active (non-removed) `LISTENER_IDL_HANDLER` record for
    /// `(target_key, type_name)` in `DOM_LISTENERS_ROOT`.
    pub(crate) fn dom_find_active_idl_handler(
        &mut self,
        target_key: &str,
        type_name: &str,
    ) -> Result<Option<Val<'gc>>, Fail<'gc>> {
        if self
            .scope
            .handle_from_named_root::<JsCell>(DOM_LISTENERS_ROOT)
            .is_err()
        {
            return Ok(None);
        }
        let records = self.dom_listener_snapshot(target_key, type_name)?;
        for record in records {
            if record.cell.is_none() {
                continue;
            }
            let flags = self.dom_record_flags(record)?;
            if flags & LISTENER_REMOVED != 0 || flags & LISTENER_IDL_HANDLER == 0 {
                continue;
            }
            return Ok(Some(record));
        }
        Ok(None)
    }

    pub(crate) fn dom_has_active_idl_handler(
        &mut self,
        target_key: &str,
        type_name: &str,
    ) -> Result<bool, Fail<'gc>> {
        Ok(self
            .dom_find_active_idl_handler(target_key, type_name)?
            .is_some())
    }

    /// Activates or updates in place the IDL event handler for `(target_key, type_name)`.
    ///
    /// Spec: WHATWG HTML §8.1.7.1 ("activate an event handler").
    pub(crate) fn dom_activate_or_update_idl_handler(
        &mut self,
        target_key: &str,
        type_name: &str,
        callback: Val<'gc>,
    ) -> Result<(), Fail<'gc>> {
        if super::dom_event::is_animation_event_type(type_name) {
            self.has_animation_event_listeners = true;
        }
        if let Some(existing) = self.dom_find_active_idl_handler(target_key, type_name)? {
            self.set_str(existing, "2", callback, true)?;
            return Ok(());
        }
        self.with_native_roots(|vm| {
            let cb_root = vm.root_native(callback);
            let root = vm
                .scope
                .handle_from_named_root::<JsCell>(DOM_LISTENERS_ROOT)
                .map_err(fail_gc)?;
            let reg_root = vm.root_native(Val::from_cell(root));
            let record = vm.new_array()?;
            let rec_root = vm.root_native(record);
            let key_str = vm.new_string(target_key)?;
            vm.set_str(rec_root.get(vm), "0", key_str, true)?;
            let type_str = vm.new_string(type_name)?;
            vm.set_str(rec_root.get(vm), "1", type_str, true)?;
            vm.set_str(rec_root.get(vm), "2", cb_root.get(vm), true)?;
            vm.set_str(
                rec_root.get(vm),
                RECORD_FLAGS_SLOT,
                Val::number(f64::from(LISTENER_IDL_HANDLER)),
                true,
            )?;
            vm.set_str(rec_root.get(vm), "4", Val::undef(), true)?;
            let index = vm.dom_listener_count(reg_root.get(vm))?;
            vm.set_str(reg_root.get(vm), &index.to_string(), rec_root.get(vm), true)?;
            vm.dom_listener_bucket_push(reg_root.get(vm), target_key, type_name, rec_root.get(vm))?;
            Ok(())
        })
    }

    /// Deactivates any active IDL event handler for `(target_key, type_name)`.
    ///
    /// Spec: WHATWG HTML §8.1.7.1 ("deactivate an event handler").
    pub(crate) fn dom_deactivate_idl_handler(
        &mut self,
        target_key: &str,
        type_name: &str,
    ) -> Result<(), Fail<'gc>> {
        if let Some(existing) = self.dom_find_active_idl_handler(target_key, type_name)? {
            let flags = self.dom_record_flags(existing)?;
            self.dom_set_record_flags(existing, flags | LISTENER_REMOVED)?;
        }
        Ok(())
    }

    fn idl_global_handler_get(
        &mut self,
        this: Val<'gc>,
        attr_name: &str,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let (target_key, element_handle) = match self.idl_global_handler_target(this) {
            Ok(target) => target,
            // Spec: WHATWG HTML §8.1.7.2 `[LegacyLenientThis]` on the two
            // mouse transition handlers returns undefined for a wrong receiver.
            Err(_) if matches!(attr_name, "onmouseenter" | "onmouseleave") => {
                return Ok(Val::undef());
            }
            Err(fail) => return Err(fail),
        };
        let type_name = handler_attr_to_event_type(attr_name);
        if let Some(record) = self.dom_find_active_idl_handler(&target_key, type_name)? {
            let cb = self.get_str(record, "2")?;
            if self.is_callable(cb)? {
                return Ok(cb);
            }
        }
        if let Some(handle) = element_handle
            && !self.dom_idl_handler_overridden(&target_key, type_name)?
            && let Some(compiled) = self.dom_event_handler_content(handle, type_name, attr_name)?
        {
            self.dom_activate_or_update_idl_handler(&target_key, type_name, compiled)?;
            return Ok(compiled);
        }
        Ok(Val::null())
    }

    fn idl_global_handler_set(
        &mut self,
        this: Val<'gc>,
        attr_name: &str,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let (target_key, _) = match self.idl_global_handler_target(this) {
            Ok(target) => target,
            Err(_) if matches!(attr_name, "onmouseenter" | "onmouseleave") => {
                return Ok(Val::undef());
            }
            Err(fail) => return Err(fail),
        };
        let type_name = handler_attr_to_event_type(attr_name);
        self.dom_mark_idl_handler_overridden(&target_key, type_name)?;
        if self.is_callable(value)? {
            self.dom_activate_or_update_idl_handler(&target_key, type_name, value)?;
        } else {
            self.dom_deactivate_idl_handler(&target_key, type_name)?;
        }
        Ok(Val::undef())
    }

    /// Document-only special event handler IDL attributes
    /// (`onreadystatechange` and `onvisibilitychange`, WHATWG HTML §4.5).
    ///
    /// The handler lives in the realm listener registry under the document
    /// handle key, so a dispatched `readystatechange`/`visibilitychange` event
    /// reaches it in registration order with `addEventListener` listeners.
    pub(crate) fn dom_document_special_handler_get(
        &mut self,
        this: Val<'gc>,
        type_name: &str,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_document_handle(this)?;
        let key = handle.to_string();
        if let Some(record) = self.dom_find_active_idl_handler(&key, type_name)? {
            let callback = self.get_str(record, "2")?;
            if self.is_callable(callback)? {
                return Ok(callback);
            }
        }
        Ok(Val::null())
    }

    /// Setter for a document-only special event handler IDL attribute.
    pub(crate) fn dom_document_special_handler_set(
        &mut self,
        this: Val<'gc>,
        type_name: &str,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.dom_document_handle(this)?;
        let key = handle.to_string();
        self.dom_mark_idl_handler_overridden(&key, type_name)?;
        if self.is_callable(value)? {
            self.dom_activate_or_update_idl_handler(&key, type_name, value)?;
        } else {
            self.dom_deactivate_idl_handler(&key, type_name)?;
        }
        Ok(Val::undef())
    }

    fn idl_window_handler_get(
        &mut self,
        this: Val<'gc>,
        attr_name: &str,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let body_handle = self.idl_window_handler_target(this)?;
        let type_name = attr_name.strip_prefix("on").unwrap_or(attr_name);
        if let Some(record) = self.dom_find_active_idl_handler(WINDOW_TARGET_KEY, type_name)? {
            let cb = self.get_str(record, "2")?;
            if self.is_callable(cb)? {
                return Ok(cb);
            }
        }
        let check_handle = match body_handle {
            Some(h) => Some(h),
            None => self.dom_host_call(|h| h.body())?,
        };
        if let Some(handle) = check_handle
            && !self.dom_idl_handler_overridden(WINDOW_TARGET_KEY, type_name)?
            && let Some(compiled) = self.dom_event_handler_content(handle, type_name, attr_name)?
        {
            self.dom_activate_or_update_idl_handler(WINDOW_TARGET_KEY, type_name, compiled)?;
            return Ok(compiled);
        }
        Ok(Val::null())
    }

    fn idl_window_handler_set(
        &mut self,
        this: Val<'gc>,
        attr_name: &str,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let _ = self.idl_window_handler_target(this)?;
        let type_name = attr_name.strip_prefix("on").unwrap_or(attr_name);
        self.dom_mark_idl_handler_overridden(WINDOW_TARGET_KEY, type_name)?;
        if self.is_callable(value)? {
            self.dom_activate_or_update_idl_handler(WINDOW_TARGET_KEY, type_name, value)?;
        } else {
            self.dom_deactivate_idl_handler(WINDOW_TARGET_KEY, type_name)?;
        }
        Ok(Val::undef())
    }

    /// `new Image(optional unsigned long width, optional unsigned long height)`
    /// (WHATWG HTML §4.8.4).
    fn html_image_constructor(
        &mut self,
        args: &[Val<'gc>],
        new_target: Val<'gc>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !construct {
            return Err(
                self.type_error("Failed to construct 'Image': Please use the 'new' operator")
            );
        }
        let width_opt = match args.first().copied() {
            Some(v) if !self.is_undefined(v) => Some(self.dom_unsigned_long(v)?),
            _ => None,
        };
        let height_opt = match args.get(1).copied() {
            Some(v) if !self.is_undefined(v) => Some(self.dom_unsigned_long(v)?),
            _ => None,
        };
        let doc_handle = self.dom_host_call(|host| Ok(host.handle_of_document()))?;
        let img_handle = self.dom_host_call(|host| host.create_element_in(doc_handle, "img"))?;
        if let Some(w) = width_opt {
            let s = w.to_string();
            self.dom_host_call(|host| host.set_attribute(img_handle, "width", &s))?;
        }
        if let Some(h) = height_opt {
            let s = h.to_string();
            self.dom_host_call(|host| host.set_attribute(img_handle, "height", &s))?;
        }
        let wrapped = self.dom_wrap(img_handle)?;
        // Only override prototype when `new_target` is a subclass of `Image`,
        // not `Image` itself (whose `.prototype` is already `HTMLImageElement.prototype`).
        let default_proto = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_HTML_IMAGE_PROTO_ROOT)
            .ok();
        if let Some(nt_cell) = new_target.cell {
            let nt_proto = self.get_str(Val::from_cell(nt_cell), "prototype")?;
            if let (Some(nt_proto_cell), Some(img_proto)) = (nt_proto.cell, default_proto)
                && nt_proto_cell.compressed() == img_proto.compressed()
            {
                return Ok(wrapped);
            }
        }
        apply_new_target(self, wrapped, new_target)
    }

    /// `new Option(text = "", value, defaultSelected = false, selected = false)`
    /// (WHATWG HTML §4.10.10).
    fn html_option_constructor(
        &mut self,
        args: &[Val<'gc>],
        new_target: Val<'gc>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !construct {
            return Err(
                self.type_error("Failed to construct 'Option': Please use the 'new' operator")
            );
        }
        let text = match args.first().copied() {
            Some(v) if !self.is_undefined(v) => self.to_string(v)?,
            _ => String::new(),
        };
        let value = match args.get(1).copied() {
            Some(v) if !self.is_undefined(v) => Some(self.to_string(v)?),
            _ => None,
        };
        let default_selected = match args.get(2).copied() {
            Some(v) if !self.is_undefined(v) => self.to_boolean(v)?,
            _ => false,
        };
        let selected = match args.get(3).copied() {
            Some(v) if !self.is_undefined(v) => self.to_boolean(v)?,
            _ => false,
        };
        let doc_handle = self.dom_host_call(|host| Ok(host.handle_of_document()))?;
        let opt_handle = self.dom_host_call(|host| host.create_element_in(doc_handle, "option"))?;
        if !text.is_empty() {
            let text_node = self.dom_host_call(|host| host.create_text_in(doc_handle, &text))?;
            self.dom_host_call(|host| host.append_child(opt_handle, text_node))?;
        }
        if let Some(val) = value {
            self.dom_host_call(|host| host.set_attribute(opt_handle, "value", &val))?;
        }
        if default_selected || selected {
            self.dom_host_call(|host| host.set_attribute(opt_handle, "selected", ""))?;
        }
        let wrapped = self.dom_wrap(opt_handle)?;
        let default_proto = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_HTML_OPTION_PROTO_ROOT)
            .ok();
        if let Some(nt_cell) = new_target.cell {
            let nt_proto = self.get_str(Val::from_cell(nt_cell), "prototype")?;
            if let (Some(nt_proto_cell), Some(opt_proto)) = (nt_proto.cell, default_proto)
                && nt_proto_cell.compressed() == opt_proto.compressed()
            {
                return Ok(wrapped);
            }
        }
        apply_new_target(self, wrapped, new_target)
    }
}
