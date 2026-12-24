use super::*;

impl crate::Realm {
    /// Whether the hidden `web.dom.lastError` slot holds a recorded handler or
    /// listener exception.
    ///
    /// Test-only: no web-facing API exposes the realm's exception slot, so the
    /// VM's integration tests use this to prove that a throwing
    /// `on<type>` handler was recorded as data instead of aborting dispatch.
    #[cfg(test)]
    pub(crate) fn dom_last_error_present(&mut self) -> Result<bool, crate::VmError> {
        self.with_interp(|vm| {
            let root = vm
                .scope
                .handle_from_named_root::<JsCell>(DOM_LAST_ERROR_ROOT)
                .map_err(fail_gc)
                .map_err(|fail| vm.fail_to_vm(fail))?;
            let value = vm
                .get_str(Val::from_cell(root), "0")
                .map_err(|fail| vm.fail_to_vm(fail))?;
            Ok(!vm.is_undefined(value))
        })
    }

    /// Fires a `load` event at the DOM node identified by `handle` (WHATWG HTML §4.8.5, §4.8.7).
    ///
    /// # Errors
    /// Returns [`crate::VmError`] when the callback throws or the interpreter fails.
    pub fn fire_dom_load(&mut self, handle: u64) -> Result<(), crate::VmError> {
        self.with_interp(|vm| {
            vm.fire_element_load(handle)
                .map_err(|fail| vm.fail_to_vm(fail))
        })
    }

    /// Fires an `error` event at the DOM node identified by `handle` (WHATWG HTML §4.12.1).
    ///
    /// # Errors
    /// Returns [`crate::VmError`] when the callback throws or the interpreter fails.
    pub fn fire_dom_error(&mut self, handle: u64) -> Result<(), crate::VmError> {
        self.with_interp(|vm| {
            vm.fire_element_error(handle)
                .map_err(|fail| vm.fail_to_vm(fail))
        })
    }

    /// Fires a non-bubbling SMIL timing event (`beginEvent`, `endEvent`,
    /// `repeatEvent`) at the animation element `handle`, together with its
    /// handler-attribute alias (`begin`, `end`, `repeat`), so `onbegin=""`
    /// content handlers run (SMIL Animation §3.6.8). `detail` carries the
    /// 1-based repeat iteration for `repeatEvent` and 0 otherwise; `elapsed_s`
    /// is the elapsed animation time in seconds.
    ///
    /// # Errors
    /// Returns [`crate::VmError`] when a listener throws or the interpreter fails.
    pub fn fire_svg_animation_timing_event(
        &mut self,
        handle: u64,
        type_name: &str,
        alias: &str,
        detail: f64,
        elapsed_s: f64,
    ) -> Result<(), crate::VmError> {
        self.with_interp(|vm| {
            vm.fire_element_svg_timing_event(handle, type_name, detail, elapsed_s)
                .and_then(|()| vm.fire_element_svg_timing_event(handle, alias, detail, elapsed_s))
                .map_err(|fail| vm.fail_to_vm(fail))
        })
    }

    /// Sets `document.currentScript` to the DOM wrapper for `handle`, or `null`
    /// when `None` (WHATWG HTML §4.12.1).
    ///
    /// # Errors
    /// Returns [`crate::VmError`] when the realm cannot update the document object.
    pub fn set_current_script(&mut self, handle: Option<u64>) -> Result<(), crate::VmError> {
        self.with_interp(|vm| {
            vm.with_native_roots(|vm| {
                let doc = vm.get_str(Val::from_cell(vm.global), "document")?;
                if doc.cell().is_none() {
                    return Ok(());
                }
                let doc_root = vm.root_native(doc);
                let value = match handle {
                    Some(id) => vm.dom_wrap(id)?,
                    None => Val::null(),
                };
                let value_root = vm.root_native(value);
                let Some(doc_cell) = doc_root.get(vm).cell() else {
                    return Ok(());
                };
                let key = PKey::Str("currentScript".into());
                vm.def_val(doc_cell, &key, value_root.get(vm), true, true, true)
            })
            .map_err(|fail| vm.fail_to_vm(fail))
        })
    }

    /// Fires a host-generated mouse event at the DOM node identified by
    /// `handle`, returning `false` when a listener canceled the event (so the
    /// caller must skip the activation behavior).
    ///
    /// Spec: UI Events §3.2/§5.3, WHATWG DOM §2.9, WHATWG HTML §6.5.
    ///
    /// # Errors
    /// Returns [`crate::VmError`] when a listener throws or the interpreter fails.
    pub fn fire_dom_mouse_event(
        &mut self,
        handle: u64,
        kind: HostMouseEvent,
        client_x: f64,
        client_y: f64,
        button: u16,
    ) -> Result<bool, crate::VmError> {
        self.with_interp(|vm| {
            vm.fire_host_mouse_event(handle, kind, client_x, client_y, button)
                .map_err(|fail| vm.fail_to_vm(fail))
        })
    }

    /// Fires a `transitionend` event at the DOM node identified by `handle`
    /// (CSS Transitions Level 2 §4). `elapsed_s` is the active-phase duration
    /// in seconds, excluding delay.
    ///
    /// # Errors
    /// Returns [`crate::VmError`] when the callback throws or the interpreter fails.
    pub fn fire_transition_end(
        &mut self,
        handle: u64,
        property: &str,
        elapsed_s: f64,
        pseudo_element: &str,
    ) -> Result<(), crate::VmError> {
        self.with_interp(|vm| {
            vm.fire_transition_end_event(handle, property, elapsed_s, pseudo_element)
                .map_err(|fail| vm.fail_to_vm(fail))
        })
    }

    /// Fires a trusted `TransitionEvent` (`transitionrun`, `transitionstart`,
    /// `transitioncancel`, `transitionend`) at `handle` (CSS Transitions Level 2 §4).
    ///
    /// # Errors
    /// Returns [`crate::VmError`] when dispatch fails.
    pub fn fire_transition_event(
        &mut self,
        handle: u64,
        type_name: &str,
        property: &str,
        elapsed_s: f64,
        pseudo_element: &str,
    ) -> Result<(), crate::VmError> {
        self.with_interp(|vm| {
            vm.fire_transition_event_internal(
                handle,
                type_name,
                property,
                elapsed_s,
                pseudo_element,
            )
            .map_err(|fail| vm.fail_to_vm(fail))
        })
    }

    /// Fires a trusted CSS `AnimationEvent` (`animationstart`, `animationiteration`,
    /// `animationend`, `animationcancel`) at `handle` (CSS Animations Level 1 §4.2).
    ///
    /// # Errors
    /// Returns [`crate::VmError`] when dispatch fails.
    pub fn fire_animation_event(
        &mut self,
        handle: u64,
        type_name: &str,
        animation_name: &str,
        elapsed_s: f64,
        pseudo_element: &str,
    ) -> Result<(), crate::VmError> {
        self.with_interp(|vm| {
            vm.fire_animation_event_internal(
                handle,
                type_name,
                animation_name,
                elapsed_s,
                pseudo_element,
            )
            .map_err(|fail| vm.fail_to_vm(fail))
        })
    }

    /// Dispatches a batch of trusted CSS animation events in a single VM epoch.
    ///
    /// Spec: CSS Animations 1 §4.2.
    ///
    /// # Errors
    /// Returns [`crate::VmError`] when dispatch fails.
    pub fn fire_animation_events_batch(
        &mut self,
        events: &[(u64, &str, &str, f64, &str)],
    ) -> Result<(), crate::VmError> {
        if events.is_empty() {
            return Ok(());
        }
        self.with_interp(|vm| {
            for &(handle, type_name, animation_name, elapsed_s, pseudo_element) in events {
                vm.fire_animation_event_internal(
                    handle,
                    type_name,
                    animation_name,
                    elapsed_s,
                    pseudo_element,
                )
                .map_err(|fail| vm.fail_to_vm(fail))?;
            }
            Ok(())
        })
    }

    /// Drains pending `<details>` toggle tasks and dispatches trusted `toggle` events.
    ///
    /// # Errors
    /// Returns [`crate::VmError`] when dispatch fails.
    pub fn flush_details_toggles(&mut self) -> Result<usize, crate::VmError> {
        self.with_interp(|vm| {
            vm.flush_details_toggles_internal()
                .map_err(|fail| vm.fail_to_vm(fail))
        })
    }

    /// Fires trusted document readiness (`readystatechange`, `DOMContentLoaded`)
    /// up to the `"complete"` state.
    ///
    /// # Errors
    /// Returns [`crate::VmError`] when dispatch fails.
    pub fn fire_dom_content_loaded(&mut self) -> Result<(), crate::VmError> {
        self.with_interp(|vm| {
            vm.fire_dom_content_loaded_internal()
                .map_err(|fail| vm.fail_to_vm(fail))
        })
    }

    /// Fires trusted `load` at `window`.
    ///
    /// # Errors
    /// Returns [`crate::VmError`] when dispatch fails.
    pub fn fire_window_load(&mut self) -> Result<(), crate::VmError> {
        self.with_interp(|vm| {
            vm.fire_window_load_internal()
                .map_err(|fail| vm.fail_to_vm(fail))
        })
    }

    /// Fires trusted `DOMContentLoaded` on `document` and trusted `load` on `window`.
    ///
    /// # Errors
    /// Returns [`crate::VmError`] when dispatch fails.
    pub fn fire_dom_content_loaded_and_window_load(&mut self) -> Result<(), crate::VmError> {
        self.with_interp(|vm| {
            vm.fire_dom_content_loaded_and_window_load_internal()
                .map_err(|fail| vm.fail_to_vm(fail))
        })
    }
}
