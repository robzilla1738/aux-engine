//! Trusted host-dispatched UI, pointer, wheel, keyboard, composition, input,
//! focus, and touch events.
//!
//! Spec: WHATWG DOM §2.9, UI Events §5.2–§5.8, Pointer Events 3 §5 & §9,
//! Touch Events 2 §5. Every event allocated here sets `FLAG_TRUSTED` and runs
//! through [`Interp::dom_dispatch_path_host_trusted`] without evaluating JS.

use super::*;

/// Native function id for `PointerEvent.getCoalescedEvents`.
pub(crate) const N_POINTER_GET_COALESCED: u32 = 34_101;
/// Native function id for `PointerEvent.getPredictedEvents`.
pub(crate) const N_POINTER_GET_PREDICTED: u32 = 34_102;

const H_COALESCED: &str = "\0coalesced";
const H_PREDICTED: &str = "\0predicted";

/// Modifier flags matching `idl/input.aeidl` (`1` alt, `2` ctrl, `4` meta, `8` shift).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[allow(clippy::struct_excessive_bools)]
pub struct HostInputModifiers {
    /// Alt / Option.
    pub alt: bool,
    /// Control.
    pub ctrl: bool,
    /// Meta / Command.
    pub meta: bool,
    /// Shift.
    pub shift: bool,
}

impl HostInputModifiers {
    /// Decodes the wire modifier bitmask (`1` alt, `2` ctrl, `4` meta, `8` shift).
    #[must_use]
    pub const fn from_bits(bits: u8) -> Self {
        Self {
            alt: bits & 1 != 0,
            ctrl: bits & 2 != 0,
            meta: bits & 4 != 0,
            shift: bits & 8 != 0,
        }
    }

    /// Encodes modifiers into the wire bitmask.
    #[must_use]
    pub const fn to_bits(self) -> u8 {
        (self.alt as u8)
            | ((self.ctrl as u8) << 1)
            | ((self.meta as u8) << 2)
            | ((self.shift as u8) << 3)
    }
}

/// One trusted mouse event payload beyond [`HostMouseEvent`].
#[derive(Debug, Clone, Copy)]
pub struct HostMouseData<'a> {
    /// DOM event type (e.g. `"mousemove"`, `"mousedown"`, `"click"`).
    pub type_name: &'a str,
    /// Viewport X coordinate in CSS pixels.
    pub client_x: f64,
    /// Viewport Y coordinate in CSS pixels.
    pub client_y: f64,
    /// Triggering button (`-1` when none).
    pub button: i32,
    /// Active button bitmask.
    pub buttons: u16,
    /// UI Events `detail` (click count for clicks, `0` otherwise).
    pub detail: u32,
    /// Active modifier keys.
    pub modifiers: HostInputModifiers,
    /// Whether the event bubbles.
    pub bubbles: bool,
    /// Whether the event is cancelable.
    pub cancelable: bool,
    /// Optional `relatedTarget` DOM handle (`mouseover`/`mouseout`/`mouseenter`/`mouseleave`).
    pub related_target: Option<u64>,
}

/// One coordinate/stylus sample inside a [`HostPointerData`].
#[derive(Debug, Clone, Copy, Default)]
pub struct HostPointerSample {
    /// Viewport X coordinate in CSS pixels.
    pub client_x: f64,
    /// Viewport Y coordinate in CSS pixels.
    pub client_y: f64,
    /// Normalized contact pressure in `[0.0, 1.0]`.
    pub pressure: f64,
    /// X-axis tilt in degrees.
    pub tilt_x: f64,
    /// Y-axis tilt in degrees.
    pub tilt_y: f64,
    /// Barrel twist in degrees.
    pub twist: f64,
}

/// One trusted `PointerEvent` payload (Pointer Events 3 §5).
#[derive(Debug, Clone, Copy)]
pub struct HostPointerData<'a> {
    /// DOM event type (`"pointerdown"`, `"pointermove"`, `"gotpointercapture"`, ...).
    pub type_name: &'a str,
    /// Stable pointer identifier.
    pub pointer_id: i32,
    /// Hardware pointer type (`"mouse"`, `"pen"`, or `"touch"`).
    pub pointer_type: &'a str,
    /// Primary sample for this event.
    pub sample: HostPointerSample,
    /// Contact width in CSS pixels.
    pub width: f64,
    /// Contact height in CSS pixels.
    pub height: f64,
    /// Triggering button (`-1` when none).
    pub button: i32,
    /// Active button bitmask.
    pub buttons: u16,
    /// UI Events `detail`.
    pub detail: u32,
    /// Active modifier keys.
    pub modifiers: HostInputModifiers,
    /// Whether this is the primary pointer of its type.
    pub is_primary: bool,
    /// Whether the event bubbles.
    pub bubbles: bool,
    /// Whether the event is cancelable.
    pub cancelable: bool,
    /// Optional `relatedTarget` DOM handle.
    pub related_target: Option<u64>,
    /// Coalesced historical samples since the prior frame.
    pub coalesced: &'a [HostPointerSample],
    /// Predicted future samples.
    pub predicted: &'a [HostPointerSample],
}

/// One trusted `WheelEvent` payload (UI Events §5.6).
#[derive(Debug, Clone, Copy)]
pub struct HostWheelData {
    /// Viewport X coordinate in CSS pixels.
    pub client_x: f64,
    /// Viewport Y coordinate in CSS pixels.
    pub client_y: f64,
    /// Horizontal wheel delta.
    pub delta_x: f64,
    /// Vertical wheel delta.
    pub delta_y: f64,
    /// Z-axis wheel delta.
    pub delta_z: f64,
    /// `WheelEvent.deltaMode` (`0` pixel, `1` line, `2` page).
    pub delta_mode: u32,
    /// Active modifier keys.
    pub modifiers: HostInputModifiers,
}

/// One trusted `KeyboardEvent` payload (UI Events §5.4).
#[derive(Debug, Clone, Copy)]
pub struct HostKeyData<'a> {
    /// `"keydown"` or `"keyup"`.
    pub type_name: &'a str,
    /// DOM `KeyboardEvent.key`.
    pub key: &'a str,
    /// DOM `KeyboardEvent.code`.
    pub code: &'a str,
    /// Whether the key auto-repeated.
    pub repeat: bool,
    /// Whether IME composition is active.
    pub is_composing: bool,
    /// Active modifier keys.
    pub modifiers: HostInputModifiers,
}

/// One trusted `CompositionEvent` payload (UI Events §5.7).
#[derive(Debug, Clone, Copy)]
pub struct HostCompositionData<'a> {
    /// `"compositionstart"`, `"compositionupdate"`, or `"compositionend"`.
    pub type_name: &'a str,
    /// Composition text payload.
    pub data: &'a str,
}

/// One trusted `InputEvent` payload (UI Events §5.8).
#[derive(Debug, Clone, Copy)]
pub struct HostInputEventData<'a> {
    /// `"beforeinput"` or `"input"`.
    pub type_name: &'a str,
    /// Optional inserted text (`None` maps to `null`).
    pub data: Option<&'a str>,
    /// Input type string (e.g. `"insertText"`, `"deleteContentBackward"`).
    pub input_type: &'a str,
    /// Whether IME composition is active.
    pub is_composing: bool,
    /// Whether the event is cancelable (`true` for `beforeinput`, `false` for `input`).
    pub cancelable: bool,
}

/// One trusted `FocusEvent` payload (UI Events §5.5).
#[derive(Debug, Clone, Copy)]
pub struct HostFocusData<'a> {
    /// `"focus"`, `"blur"`, `"focusin"`, or `"focusout"`.
    pub type_name: &'a str,
    /// Whether the event bubbles (`false` for `focus`/`blur`, `true` for `focusin`/`focusout`).
    pub bubbles: bool,
    /// Optional `relatedTarget` DOM handle.
    pub related_target: Option<u64>,
}

/// One contact in a trusted `TouchEvent` (Touch Events 2 §5).
#[derive(Debug, Clone, Copy)]
pub struct HostTouchPoint {
    /// Stable touch identifier.
    pub identifier: i32,
    /// Target DOM handle.
    pub target: u64,
    /// Viewport X coordinate in CSS pixels.
    pub client_x: f64,
    /// Viewport Y coordinate in CSS pixels.
    pub client_y: f64,
    /// Contact ellipse X radius.
    pub radius_x: f64,
    /// Contact ellipse Y radius.
    pub radius_y: f64,
    /// Contact rotation angle in degrees.
    pub rotation_angle: f64,
    /// Normalized contact force.
    pub force: f64,
}

/// One trusted `TouchEvent` payload (Touch Events 2 §5).
#[derive(Debug, Clone, Copy)]
pub struct HostTouchData<'a> {
    /// `"touchstart"`, `"touchmove"`, `"touchend"`, or `"touchcancel"`.
    pub type_name: &'a str,
    /// All active touches.
    pub touches: &'a [HostTouchPoint],
    /// Active touches originating on the target.
    pub target_touches: &'a [HostTouchPoint],
    /// Touches changed by this event.
    pub changed_touches: &'a [HostTouchPoint],
    /// Active modifier keys.
    pub modifiers: HostInputModifiers,
    /// Whether the event is cancelable (`false` for `touchcancel`).
    pub cancelable: bool,
}

fn finite(v: f64) -> f64 {
    if v.is_finite() { v } else { 0.0 }
}

fn legacy_key_code(key: &str) -> f64 {
    match key {
        "Backspace" => 8.0,
        "Tab" => 9.0,
        "Enter" => 13.0,
        "Shift" => 16.0,
        "Control" => 17.0,
        "Alt" => 18.0,
        "Escape" => 27.0,
        " " => 32.0,
        "PageUp" => 33.0,
        "PageDown" => 34.0,
        "End" => 35.0,
        "Home" => 36.0,
        "ArrowLeft" => 37.0,
        "ArrowUp" => 38.0,
        "ArrowRight" => 39.0,
        "ArrowDown" => 40.0,
        "Delete" => 46.0,
        "Meta" => 91.0,
        s if s.len() == 1 => f64::from(s.as_bytes()[0].to_ascii_uppercase()),
        _ => 0.0,
    }
}

impl<'gc> Interp<'gc> {
    fn dom_wrap_optional(&mut self, handle: Option<u64>) -> Result<Val<'gc>, Fail<'gc>> {
        match handle {
            Some(id) => self.dom_wrap(id),
            None => Ok(Val::null()),
        }
    }

    fn dom_store_modifiers(
        &mut self,
        cell: Gc<'gc, JsCell>,
        modifiers: HostInputModifiers,
    ) -> Result<(), Fail<'gc>> {
        self.dom_ui_store(cell, H_CTRL, Val::bool(modifiers.ctrl))?;
        self.dom_ui_store(cell, H_SHIFT, Val::bool(modifiers.shift))?;
        self.dom_ui_store(cell, H_ALT, Val::bool(modifiers.alt))?;
        self.dom_ui_store(cell, H_META, Val::bool(modifiers.meta))
    }

    fn dom_dispatch_trusted(
        &mut self,
        handle: u64,
        type_name: &str,
        composed: bool,
        event: Val<'gc>,
    ) -> Result<bool, Fail<'gc>> {
        let mut path =
            self.dom_event_dispatch_keys_composed(&handle.to_string(), type_name, composed)?;
        let activates = matches!(type_name, "click" | "auxclick" | "dblclick");
        let blocked = if activates || matches!(type_name, "mousedown" | "mouseup") {
            self.dom_disabled_control_index(&path)?
        } else {
            None
        };
        if let Some(index) = blocked {
            path.truncate(index);
        }
        let allowed = if path.is_empty() {
            true
        } else {
            let verdict = self.dom_dispatch_path_host_trusted(event, &path)?;
            let allowed = self.as_bool(verdict).unwrap_or(false);
            self.drain_microtasks()?;
            allowed
        };
        // A disabled control has no activation behaviour, so tell the
        // dispatcher there is nothing to run.
        Ok(allowed && !(activates && blocked.is_some()))
    }

    /// Where a user's mouse event stops: the first disabled form control on
    /// the event path. It and everything above it hear nothing.
    ///
    /// Spec: WHATWG HTML §4.10.18.5.
    fn dom_disabled_control_index(&mut self, path: &[String]) -> Result<Option<usize>, Fail<'gc>> {
        for (index, key) in path.iter().enumerate() {
            if let Ok(node) = key.parse::<u64>()
                && self.dom_host_call(|host| host.disabled_control(node))?
            {
                return Ok(Some(index));
            }
        }
        Ok(None)
    }

    fn dom_alloc_pointer_cell(
        &mut self,
        data: HostPointerData<'_>,
        sample: HostPointerSample,
    ) -> Result<(Gc<'gc, JsCell>, Val<'gc>), Fail<'gc>> {
        let (cell, event) = self.dom_ui_alloc(
            data.type_name,
            data.bubbles,
            data.cancelable,
            true,
            crate::native::DOM_MOUSE_EVENT_PROTO_ROOT,
        )?;
        let flags = self.dom_event_flags(cell)? | FLAG_TRUSTED;
        self.dom_event_set_flags(cell, flags)?;
        let cx = finite(sample.client_x);
        let cy = finite(sample.client_y);
        self.dom_ui_store(cell, H_VIEW, Val::null())?;
        self.dom_ui_store(cell, H_DETAIL, Val::number(f64::from(data.detail)))?;
        self.dom_ui_store(cell, H_SCREEN_X, Val::number(cx))?;
        self.dom_ui_store(cell, H_SCREEN_Y, Val::number(cy))?;
        self.dom_ui_store(cell, H_CLIENT_X, Val::number(cx))?;
        self.dom_ui_store(cell, H_CLIENT_Y, Val::number(cy))?;
        self.dom_ui_store(cell, H_BUTTON, Val::number(f64::from(data.button)))?;
        self.dom_ui_store(cell, H_BUTTONS, Val::number(f64::from(data.buttons)))?;
        self.dom_store_modifiers(cell, data.modifiers)?;
        let related = self.dom_wrap_optional(data.related_target)?;
        self.dom_ui_store(cell, H_RELATED, related)?;
        let ptype = self.new_string(data.pointer_type)?;
        self.def_val(
            cell,
            &PKey::Str("pointerId".into()),
            Val::number(f64::from(data.pointer_id)),
            true,
            true,
            true,
        )?;
        self.def_val(
            cell,
            &PKey::Str("pointerType".into()),
            ptype,
            true,
            true,
            true,
        )?;
        self.def_val(
            cell,
            &PKey::Str("width".into()),
            Val::number(finite(data.width)),
            true,
            true,
            true,
        )?;
        self.def_val(
            cell,
            &PKey::Str("height".into()),
            Val::number(finite(data.height)),
            true,
            true,
            true,
        )?;
        self.def_val(
            cell,
            &PKey::Str("pressure".into()),
            Val::number(finite(sample.pressure)),
            true,
            true,
            true,
        )?;
        self.def_val(
            cell,
            &PKey::Str("tiltX".into()),
            Val::number(finite(sample.tilt_x)),
            true,
            true,
            true,
        )?;
        self.def_val(
            cell,
            &PKey::Str("tiltY".into()),
            Val::number(finite(sample.tilt_y)),
            true,
            true,
            true,
        )?;
        self.def_val(
            cell,
            &PKey::Str("twist".into()),
            Val::number(finite(sample.twist)),
            true,
            true,
            true,
        )?;
        self.def_val(
            cell,
            &PKey::Str("isPrimary".into()),
            Val::bool(data.is_primary),
            true,
            true,
            true,
        )?;
        Ok((cell, event))
    }

    fn dom_build_pointer_samples(
        &mut self,
        data: HostPointerData<'_>,
        samples: &[HostPointerSample],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let arr = self.new_array()?;
        let arr_root = self.root_native(arr);
        let mut count = 0_u32;
        for (idx, sample) in samples.iter().enumerate() {
            let Ok(index) = u32::try_from(idx) else {
                break;
            };
            let (_, ev) = self.dom_alloc_pointer_cell(data, *sample)?;
            if let Some(arr_cell) = arr_root.get(self).cell() {
                self.def_val(arr_cell, &PKey::Index(index), ev, true, true, true)?;
                count = index + 1;
            }
        }
        if let Some(arr_cell) = arr_root.get(self).cell() {
            self.set_str(
                Val::from_cell(arr_cell),
                "length",
                Val::number(f64::from(count)),
                true,
            )?;
        }
        Ok(arr_root.get(self))
    }

    pub(crate) fn dom_pointer_event_list(
        &mut self,
        this: Val<'gc>,
        predicted: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let key = if predicted { H_PREDICTED } else { H_COALESCED };
        let val = self.get_str(this, key)?;
        if self.is_undefined(val) {
            return self.new_array();
        }
        Ok(val)
    }

    pub(crate) fn fire_host_mouse_event_with(
        &mut self,
        handle: u64,
        data: HostMouseData<'_>,
    ) -> Result<bool, Fail<'gc>> {
        let (cell, event) = self.dom_ui_alloc(
            data.type_name,
            data.bubbles,
            data.cancelable,
            true,
            crate::native::DOM_MOUSE_EVENT_PROTO_ROOT,
        )?;
        let flags = self.dom_event_flags(cell)? | FLAG_TRUSTED;
        self.dom_event_set_flags(cell, flags)?;
        let cx = finite(data.client_x);
        let cy = finite(data.client_y);
        self.dom_ui_store(cell, H_VIEW, Val::null())?;
        self.dom_ui_store(cell, H_DETAIL, Val::number(f64::from(data.detail)))?;
        self.dom_ui_store(cell, H_SCREEN_X, Val::number(cx))?;
        self.dom_ui_store(cell, H_SCREEN_Y, Val::number(cy))?;
        self.dom_ui_store(cell, H_CLIENT_X, Val::number(cx))?;
        self.dom_ui_store(cell, H_CLIENT_Y, Val::number(cy))?;
        self.dom_ui_store(cell, H_BUTTON, Val::number(f64::from(data.button)))?;
        self.dom_ui_store(cell, H_BUTTONS, Val::number(f64::from(data.buttons)))?;
        self.dom_store_modifiers(cell, data.modifiers)?;
        let related = self.dom_wrap_optional(data.related_target)?;
        self.dom_ui_store(cell, H_RELATED, related)?;
        self.dom_dispatch_trusted(handle, data.type_name, true, event)
    }

    pub(crate) fn fire_host_pointer_event(
        &mut self,
        handle: u64,
        data: HostPointerData<'_>,
    ) -> Result<bool, Fail<'gc>> {
        self.with_native_roots(|vm| {
            let (cell, event) = vm.dom_alloc_pointer_cell(data, data.sample)?;
            let ev_root = vm.root_native(event);
            let coalesced = vm.dom_build_pointer_samples(data, data.coalesced)?;
            let predicted = vm.dom_build_pointer_samples(data, data.predicted)?;
            let fp = vm.function_proto;
            let get_coalesced = crate::native::make_fn(
                &mut vm.scope,
                "getCoalescedEvents",
                0,
                N_POINTER_GET_COALESCED,
                fp,
                false,
            )
            .map_err(fail_gc)?;
            let get_predicted = crate::native::make_fn(
                &mut vm.scope,
                "getPredictedEvents",
                0,
                N_POINTER_GET_PREDICTED,
                fp,
                false,
            )
            .map_err(fail_gc)?;
            vm.dom_ui_store(cell, H_COALESCED, coalesced)?;
            vm.dom_ui_store(cell, H_PREDICTED, predicted)?;
            vm.def_val(
                cell,
                &PKey::Str("getCoalescedEvents".into()),
                Val::from_cell(get_coalesced),
                true,
                false,
                true,
            )?;
            vm.def_val(
                cell,
                &PKey::Str("getPredictedEvents".into()),
                Val::from_cell(get_predicted),
                true,
                false,
                true,
            )?;
            vm.dom_dispatch_trusted(handle, data.type_name, true, ev_root.get(vm))
        })
    }

    pub(crate) fn fire_host_wheel_event(
        &mut self,
        handle: u64,
        data: HostWheelData,
    ) -> Result<bool, Fail<'gc>> {
        let (cell, event) = self.dom_ui_alloc(
            "wheel",
            true,
            true,
            true,
            crate::native::DOM_WHEEL_EVENT_PROTO_ROOT,
        )?;
        let flags = self.dom_event_flags(cell)? | FLAG_TRUSTED;
        self.dom_event_set_flags(cell, flags)?;
        let cx = finite(data.client_x);
        let cy = finite(data.client_y);
        self.dom_ui_store(cell, H_VIEW, Val::null())?;
        self.dom_ui_store(cell, H_DETAIL, Val::number(0.0))?;
        self.dom_ui_store(cell, H_SCREEN_X, Val::number(cx))?;
        self.dom_ui_store(cell, H_SCREEN_Y, Val::number(cy))?;
        self.dom_ui_store(cell, H_CLIENT_X, Val::number(cx))?;
        self.dom_ui_store(cell, H_CLIENT_Y, Val::number(cy))?;
        self.dom_ui_store(cell, H_BUTTON, Val::number(0.0))?;
        self.dom_ui_store(cell, H_BUTTONS, Val::number(0.0))?;
        self.dom_ui_store(cell, H_RELATED, Val::null())?;
        self.dom_ui_store(cell, H_DELTAX, Val::number(finite(data.delta_x)))?;
        self.dom_ui_store(cell, H_DELTAY, Val::number(finite(data.delta_y)))?;
        self.dom_ui_store(cell, H_DELTAZ, Val::number(finite(data.delta_z)))?;
        self.dom_ui_store(cell, H_DELTAMODE, Val::number(f64::from(data.delta_mode)))?;
        self.dom_store_modifiers(cell, data.modifiers)?;
        self.dom_dispatch_trusted(handle, "wheel", true, event)
    }

    pub(crate) fn fire_host_key_event(
        &mut self,
        handle: u64,
        data: HostKeyData<'_>,
    ) -> Result<bool, Fail<'gc>> {
        let (cell, event) = self.dom_ui_alloc(
            data.type_name,
            true,
            true,
            true,
            crate::native::DOM_KEYBOARD_EVENT_PROTO_ROOT,
        )?;
        let flags = self.dom_event_flags(cell)? | FLAG_TRUSTED;
        self.dom_event_set_flags(cell, flags)?;
        let key_value = self.new_string(data.key)?;
        let code_value = self.new_string(data.code)?;
        let key_code = legacy_key_code(data.key);
        self.dom_ui_store(cell, H_VIEW, Val::null())?;
        self.dom_ui_store(cell, H_DETAIL, Val::number(0.0))?;
        self.dom_ui_store(cell, H_KEY, key_value)?;
        self.dom_ui_store(cell, H_CODE, code_value)?;
        self.dom_ui_store(cell, H_LOCATION, Val::number(0.0))?;
        self.dom_ui_store(cell, H_REPEAT, Val::bool(data.repeat))?;
        self.dom_ui_store(cell, H_COMPOSING, Val::bool(data.is_composing))?;
        self.dom_store_modifiers(cell, data.modifiers)?;
        self.dom_ui_store(cell, H_KEYCODE, Val::number(key_code))?;
        self.dom_ui_store(cell, H_CHARCODE, Val::number(0.0))?;
        self.dom_ui_store(cell, H_WHICH, Val::number(key_code))?;
        self.dom_dispatch_trusted(handle, data.type_name, true, event)
    }

    pub(crate) fn fire_host_composition_event(
        &mut self,
        handle: u64,
        data: HostCompositionData<'_>,
    ) -> Result<bool, Fail<'gc>> {
        let cancelable = data.type_name == "compositionstart";
        let (cell, event) = self.dom_ui_alloc(
            data.type_name,
            true,
            cancelable,
            true,
            crate::native::DOM_COMPOSITION_EVENT_PROTO_ROOT,
        )?;
        let flags = self.dom_event_flags(cell)? | FLAG_TRUSTED;
        self.dom_event_set_flags(cell, flags)?;
        let data_value = self.new_string(data.data)?;
        self.dom_ui_store(cell, H_VIEW, Val::null())?;
        self.dom_ui_store(cell, H_DETAIL, Val::number(0.0))?;
        self.dom_ui_store(cell, H_DATA, data_value)?;
        self.dom_dispatch_trusted(handle, data.type_name, true, event)
    }

    pub(crate) fn fire_host_input_event(
        &mut self,
        handle: u64,
        data: HostInputEventData<'_>,
    ) -> Result<bool, Fail<'gc>> {
        let (cell, event) = self.dom_ui_alloc(
            data.type_name,
            true,
            data.cancelable,
            true,
            crate::native::DOM_INPUT_EVENT_PROTO_ROOT,
        )?;
        let flags = self.dom_event_flags(cell)? | FLAG_TRUSTED;
        self.dom_event_set_flags(cell, flags)?;
        let data_value = match data.data {
            Some(s) => self.new_string(s)?,
            None => Val::null(),
        };
        let input_type_value = self.new_string(data.input_type)?;
        self.dom_ui_store(cell, H_VIEW, Val::null())?;
        self.dom_ui_store(cell, H_DETAIL, Val::number(0.0))?;
        self.dom_ui_store(cell, H_DATA, data_value)?;
        self.dom_ui_store(cell, H_COMPOSING, Val::bool(data.is_composing))?;
        self.dom_ui_store(cell, H_INPUT_TYPE, input_type_value)?;
        self.dom_dispatch_trusted(handle, data.type_name, true, event)
    }

    pub(crate) fn fire_host_focus_event(
        &mut self,
        handle: u64,
        data: HostFocusData<'_>,
    ) -> Result<(), Fail<'gc>> {
        let (cell, event) = self.dom_ui_alloc(
            data.type_name,
            data.bubbles,
            false,
            true,
            crate::native::DOM_FOCUS_EVENT_PROTO_ROOT,
        )?;
        let flags = self.dom_event_flags(cell)? | FLAG_TRUSTED;
        self.dom_event_set_flags(cell, flags)?;
        let related = self.dom_wrap_optional(data.related_target)?;
        self.dom_ui_store(cell, H_VIEW, Val::null())?;
        self.dom_ui_store(cell, H_DETAIL, Val::number(0.0))?;
        self.dom_ui_store(cell, H_RELATED, related)?;
        let _ = self.dom_dispatch_trusted(handle, data.type_name, true, event)?;
        Ok(())
    }

    fn dom_build_touch_list(&mut self, points: &[HostTouchPoint]) -> Result<Val<'gc>, Fail<'gc>> {
        let arr = self.new_array()?;
        let arr_root = self.root_native(arr);
        let mut count = 0_u32;
        for (idx, pt) in points.iter().enumerate() {
            let Ok(index) = u32::try_from(idx) else {
                break;
            };
            let obj = self.new_object()?;
            let obj_root = self.root_native(obj);
            let target = self.dom_wrap(pt.target)?;
            let cx = finite(pt.client_x);
            let cy = finite(pt.client_y);
            if let Some(cell) = obj_root.get(self).cell() {
                self.def_val(
                    cell,
                    &PKey::Str("identifier".into()),
                    Val::number(f64::from(pt.identifier)),
                    true,
                    true,
                    true,
                )?;
                self.def_val(cell, &PKey::Str("target".into()), target, true, true, true)?;
                self.def_val(
                    cell,
                    &PKey::Str("clientX".into()),
                    Val::number(cx),
                    true,
                    true,
                    true,
                )?;
                self.def_val(
                    cell,
                    &PKey::Str("clientY".into()),
                    Val::number(cy),
                    true,
                    true,
                    true,
                )?;
                self.def_val(
                    cell,
                    &PKey::Str("pageX".into()),
                    Val::number(cx),
                    true,
                    true,
                    true,
                )?;
                self.def_val(
                    cell,
                    &PKey::Str("pageY".into()),
                    Val::number(cy),
                    true,
                    true,
                    true,
                )?;
                self.def_val(
                    cell,
                    &PKey::Str("screenX".into()),
                    Val::number(cx),
                    true,
                    true,
                    true,
                )?;
                self.def_val(
                    cell,
                    &PKey::Str("screenY".into()),
                    Val::number(cy),
                    true,
                    true,
                    true,
                )?;
                self.def_val(
                    cell,
                    &PKey::Str("radiusX".into()),
                    Val::number(finite(pt.radius_x)),
                    true,
                    true,
                    true,
                )?;
                self.def_val(
                    cell,
                    &PKey::Str("radiusY".into()),
                    Val::number(finite(pt.radius_y)),
                    true,
                    true,
                    true,
                )?;
                self.def_val(
                    cell,
                    &PKey::Str("rotationAngle".into()),
                    Val::number(finite(pt.rotation_angle)),
                    true,
                    true,
                    true,
                )?;
                self.def_val(
                    cell,
                    &PKey::Str("force".into()),
                    Val::number(finite(pt.force)),
                    true,
                    true,
                    true,
                )?;
            }
            if let Some(arr_cell) = arr_root.get(self).cell() {
                self.def_val(
                    arr_cell,
                    &PKey::Index(index),
                    obj_root.get(self),
                    true,
                    true,
                    true,
                )?;
                count = index + 1;
            }
        }
        if let Some(arr_cell) = arr_root.get(self).cell() {
            self.set_str(
                Val::from_cell(arr_cell),
                "length",
                Val::number(f64::from(count)),
                true,
            )?;
        }
        Ok(arr_root.get(self))
    }

    pub(crate) fn fire_host_touch_event(
        &mut self,
        handle: u64,
        data: HostTouchData<'_>,
    ) -> Result<bool, Fail<'gc>> {
        self.with_native_roots(|vm| {
            let (cell, event) = vm.dom_ui_alloc(
                data.type_name,
                true,
                data.cancelable,
                true,
                crate::native::DOM_TOUCH_EVENT_PROTO_ROOT,
            )?;
            let ev_root = vm.root_native(event);
            let flags = vm.dom_event_flags(cell)? | FLAG_TRUSTED;
            vm.dom_event_set_flags(cell, flags)?;
            vm.dom_ui_store(cell, H_VIEW, Val::null())?;
            vm.dom_ui_store(cell, H_DETAIL, Val::number(0.0))?;
            vm.dom_store_modifiers(cell, data.modifiers)?;
            let touches = vm.dom_build_touch_list(data.touches)?;
            let target_touches = vm.dom_build_touch_list(data.target_touches)?;
            let changed_touches = vm.dom_build_touch_list(data.changed_touches)?;
            vm.def_val(
                cell,
                &PKey::Str("touches".into()),
                touches,
                true,
                true,
                true,
            )?;
            vm.def_val(
                cell,
                &PKey::Str("targetTouches".into()),
                target_touches,
                true,
                true,
                true,
            )?;
            vm.def_val(
                cell,
                &PKey::Str("changedTouches".into()),
                changed_touches,
                true,
                true,
                true,
            )?;
            vm.dom_dispatch_trusted(handle, data.type_name, true, ev_root.get(vm))
        })
    }
}
