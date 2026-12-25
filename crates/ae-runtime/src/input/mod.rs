//! Platform-agnostic trusted native input engine.
//!
//! Spec: UI Events §3 & §5, Pointer Events 3 §5 & §9, Touch Events 2 §5,
//! WHATWG DOM §2.9, WHATWG HTML §6.5.
//!
//! Every event processed here dispatches through typed [`InputEventSink`]
//! methods backed by `ae_js_vm::Realm::fire_dom_*` (which set `FLAG_TRUSTED`
//! without evaluating JavaScript).

use ae_base::NodeSlot;

pub mod capture;
pub mod dispatch;
pub mod edit;
pub mod hit_test;
mod keyboard;

pub use capture::{CaptureTransition, PointerCaptureTable};
pub use dispatch::{DispatchOutcome, InputDispatcher, event_path_elements, wheel_pixel_delta};
pub use edit::TextEdit;
pub use hit_test::{
    FocusCandidate, closest_link_slot, collect_focusables, document_fallback_target,
};

/// Modifier bitmask matching `idl/input.aeidl` (`1` alt, `2` ctrl, `4` meta, `8` shift).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[allow(clippy::struct_excessive_bools)]
pub struct InputModifiers {
    /// Alt / Option.
    pub alt: bool,
    /// Control.
    pub ctrl: bool,
    /// Meta / Command.
    pub meta: bool,
    /// Shift.
    pub shift: bool,
}

impl InputModifiers {
    /// Decodes the wire modifier bitmask.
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

/// The `buttons` bit of a DOM `button` number.
///
/// Spec: UI Events §5.3.1: the secondary button (`button` 2) is bit 2 and the
/// auxiliary button (`button` 1) is bit 4.
#[must_use]
pub const fn buttons_for(button: u16) -> u16 {
    match button {
        0 => 1,
        1 => 4,
        2 => 2,
        3 => 8,
        4 => 16,
        _ => 0,
    }
}

/// Hardware class matching Pointer Events 3 §5.1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NativePointerType {
    /// Mouse pointer.
    #[default]
    Mouse,
    /// Stylus / pen.
    Pen,
    /// Touch contact.
    Touch,
}

impl NativePointerType {
    /// DOM `PointerEvent.pointerType` string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Mouse => "mouse",
            Self::Pen => "pen",
            Self::Touch => "touch",
        }
    }
}

/// Pointer lifecycle action matching `idl/input.aeidl`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativePointerAction {
    /// Contact or button pressed.
    Down,
    /// Contact or button released.
    Up,
    /// Position updated.
    Move,
    /// Contact cancelled by platform or capture transfer.
    Cancel,
    /// Pointer entered view.
    Enter,
    /// Pointer left view.
    Leave,
}

/// One sampled pointer coordinate and stylus state.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct PointerSample {
    /// Viewport X coordinate in CSS pixels.
    pub x: f64,
    /// Viewport Y coordinate in CSS pixels.
    pub y: f64,
    /// Normalized pressure in `[0.0, 1.0]`.
    pub pressure: f64,
    /// X-axis tilt in degrees.
    pub tilt_x: f64,
    /// Y-axis tilt in degrees.
    pub tilt_y: f64,
    /// Barrel twist in degrees.
    pub twist: f64,
    /// Event timestamp in monotonic microseconds.
    pub timestamp_us: u64,
}

/// Trusted native pointer event with optional coalesced and predicted samples.
#[derive(Debug, Clone, PartialEq)]
pub struct NativePointerEvent {
    /// Stable pointer contact identifier.
    pub pointer_id: i32,
    /// Hardware class.
    pub pointer_type: NativePointerType,
    /// Lifecycle action.
    pub action: NativePointerAction,
    /// Triggering button (`-1` when none).
    pub button: i32,
    /// Active button bitmask.
    pub buttons: u16,
    /// Consecutive click count.
    pub click_count: u8,
    /// Active modifiers.
    pub modifiers: InputModifiers,
    /// Whether this is the primary pointer of its type.
    pub is_primary: bool,
    /// Current sample.
    pub sample: PointerSample,
    /// Coalesced historical samples since the previous frame.
    pub coalesced: Vec<PointerSample>,
    /// Platform-predicted future samples.
    pub predicted: Vec<PointerSample>,
}

/// Wheel delta unit matching DOM `WheelEvent.deltaMode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NativeWheelDeltaMode {
    /// CSS pixels (`0`).
    #[default]
    Pixel = 0,
    /// Lines (`1`).
    Line = 1,
    /// Pages (`2`).
    Page = 2,
}

/// Trusted native wheel/trackpad scroll event.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NativeWheelEvent {
    /// Viewport X coordinate in CSS pixels.
    pub x: f64,
    /// Viewport Y coordinate in CSS pixels.
    pub y: f64,
    /// Horizontal delta.
    pub dx: f64,
    /// Vertical delta.
    pub dy: f64,
    /// Z-axis delta.
    pub dz: f64,
    /// Delta unit.
    pub delta_mode: NativeWheelDeltaMode,
    /// Active modifiers.
    pub modifiers: InputModifiers,
    /// Event timestamp in monotonic microseconds.
    pub timestamp_us: u64,
}

/// Key transition direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeKeyAction {
    /// Key pressed.
    Down,
    /// Key released.
    Up,
}

/// Trusted native keyboard event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeKeyEvent {
    /// Key direction.
    pub action: NativeKeyAction,
    /// DOM `KeyboardEvent.key`.
    pub key: String,
    /// DOM `KeyboardEvent.code`.
    pub code: String,
    /// Printable text generated by this press, if any.
    pub text: String,
    /// Active modifiers.
    pub modifiers: InputModifiers,
    /// Auto-repeat flag.
    pub repeat: bool,
    /// Whether IME composition is active.
    pub is_composing: bool,
    /// Event timestamp in monotonic microseconds.
    pub timestamp_us: u64,
}

/// IME composition phase.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeCompositionAction {
    /// Composition started.
    Start,
    /// Marked preedit text updated.
    Preedit,
    /// Marked text committed.
    Commit,
    /// Composition cancelled.
    Cancel,
}

/// Trusted native IME composition update.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeCompositionEvent {
    /// Composition phase.
    pub action: NativeCompositionAction,
    /// Composition text (empty for `Cancel`).
    pub text: String,
    /// Event timestamp in monotonic microseconds.
    pub timestamp_us: u64,
}

/// Single multi-touch contact.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NativeTouchPoint {
    /// Stable touch identifier.
    pub id: i32,
    /// Viewport X coordinate in CSS pixels.
    pub x: f64,
    /// Viewport Y coordinate in CSS pixels.
    pub y: f64,
    /// Contact ellipse X radius.
    pub radius_x: f64,
    /// Contact ellipse Y radius.
    pub radius_y: f64,
    /// Rotation angle in degrees.
    pub rotation_angle: f64,
    /// Normalized contact force.
    pub force: f64,
}

/// Trusted native multi-touch event.
#[derive(Debug, Clone, PartialEq)]
pub struct NativeTouchEvent {
    /// Lifecycle action (`Down`, `Move`, `Up`, `Cancel`).
    pub action: NativePointerAction,
    /// Contacts changed by this event.
    pub changed: Vec<NativeTouchPoint>,
    /// Active modifiers.
    pub modifiers: InputModifiers,
    /// Event timestamp in monotonic microseconds.
    pub timestamp_us: u64,
}

/// A text control's selection, in UTF-16 units.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextSelection {
    /// First selected unit.
    pub start: u32,
    /// The unit after the last selected one.
    pub end: u32,
    /// Whether the caret is at `start`, the anchor at `end`.
    pub backward: bool,
}

impl TextSelection {
    /// A collapsed selection at `offset`.
    #[must_use]
    pub const fn caret(offset: u32) -> Self {
        Self {
            start: offset,
            end: offset,
            backward: false,
        }
    }
}

/// High-level event timing metadata for INP correlation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct EventTiming {
    /// Input creation time in microseconds.
    pub start_us: u64,
    /// Dispatch start time in microseconds.
    pub processing_start_us: u64,
    /// Dispatch completion time in microseconds.
    pub processing_end_us: u64,
}

/// Typed trusted event sink decoupling [`InputDispatcher`] from the JS VM so
/// dispatch order, capture redirects, and default actions can be unit-tested
/// cleanly without spinning a realm.
pub trait InputEventSink {
    /// Dispatches a trusted `PointerEvent`. Returns `true` when not canceled.
    ///
    /// # Errors
    /// Returns a human-readable error if the realm rejects dispatch.
    fn pointer_event(
        &mut self,
        target: NodeSlot,
        type_name: &str,
        event: &NativePointerEvent,
        related_target: Option<NodeSlot>,
        bubbles: bool,
        cancelable: bool,
    ) -> Result<bool, String>;

    /// Dispatches a trusted `MouseEvent`. Returns `true` when not canceled.
    ///
    /// # Errors
    /// Returns a human-readable error if the realm rejects dispatch.
    #[allow(clippy::too_many_arguments)]
    fn mouse_event(
        &mut self,
        target: NodeSlot,
        type_name: &str,
        x: f64,
        y: f64,
        button: i32,
        buttons: u16,
        detail: u32,
        modifiers: InputModifiers,
        related_target: Option<NodeSlot>,
        bubbles: bool,
        cancelable: bool,
    ) -> Result<bool, String>;

    /// Dispatches a trusted `WheelEvent`. Returns `true` when not canceled.
    ///
    /// # Errors
    /// Returns a human-readable error if the realm rejects dispatch.
    fn wheel_event(&mut self, target: NodeSlot, event: &NativeWheelEvent) -> Result<bool, String>;

    /// Dispatches a trusted `KeyboardEvent`. Returns `true` when not canceled.
    ///
    /// # Errors
    /// Returns a human-readable error if the realm rejects dispatch.
    fn key_event(
        &mut self,
        target: NodeSlot,
        type_name: &str,
        event: &NativeKeyEvent,
    ) -> Result<bool, String>;

    /// Dispatches a trusted `CompositionEvent`. Returns `true` when not canceled.
    ///
    /// # Errors
    /// Returns a human-readable error if the realm rejects dispatch.
    fn composition_event(
        &mut self,
        target: NodeSlot,
        type_name: &str,
        data: &str,
    ) -> Result<bool, String>;

    /// Dispatches a trusted `InputEvent` (`beforeinput` or `input`).
    ///
    /// # Errors
    /// Returns a human-readable error if the realm rejects dispatch.
    fn input_event(
        &mut self,
        target: NodeSlot,
        type_name: &str,
        data: Option<&str>,
        input_type: &str,
        is_composing: bool,
        cancelable: bool,
    ) -> Result<bool, String>;

    /// A text control's selection; `None` when the realm has recorded none,
    /// which puts the caret at the end.
    ///
    /// # Errors
    /// Returns a human-readable error if the realm cannot be entered.
    fn text_selection(&mut self, target: NodeSlot) -> Result<Option<TextSelection>, String>;

    /// Moves a text control's selection after a user edit or caret key.
    ///
    /// # Errors
    /// Returns a human-readable error if the realm cannot be entered.
    fn set_text_selection(
        &mut self,
        target: NodeSlot,
        selection: TextSelection,
    ) -> Result<(), String>;

    /// Dispatches a trusted `FocusEvent`.
    ///
    /// # Errors
    /// Returns a human-readable error if the realm rejects dispatch.
    fn focus_event(
        &mut self,
        target: NodeSlot,
        type_name: &str,
        bubbles: bool,
        related_target: Option<NodeSlot>,
    ) -> Result<(), String>;

    /// Dispatches a trusted `TouchEvent`. Returns `true` when not canceled.
    ///
    /// # Errors
    /// Returns a human-readable error if the realm rejects dispatch.
    fn touch_event(
        &mut self,
        target: NodeSlot,
        type_name: &str,
        lists: TouchLists<'_>,
        modifiers: InputModifiers,
        cancelable: bool,
    ) -> Result<bool, String>;
}

/// The three WHATWG Touch Events lists of one trusted `TouchEvent`
/// (`touches`, `targetTouches`, `changedTouches`), each entry pairing a touch
/// point with the element it is dispatched against.
#[derive(Debug, Clone, Copy)]
pub struct TouchLists<'a> {
    /// All active touch points.
    pub touches: &'a [(NodeSlot, NativeTouchPoint)],
    /// Active points whose target is the event target.
    pub target_touches: &'a [(NodeSlot, NativeTouchPoint)],
    /// The points this event changed.
    pub changed_touches: &'a [(NodeSlot, NativeTouchPoint)],
}

/// Converts [`ae_js_vm::HostInputModifiers`] to [`InputModifiers`].
#[must_use]
pub const fn to_vm_modifiers(modifiers: InputModifiers) -> ae_js_vm::HostInputModifiers {
    ae_js_vm::HostInputModifiers {
        alt: modifiers.alt,
        ctrl: modifiers.ctrl,
        meta: modifiers.meta,
        shift: modifiers.shift,
    }
}

/// Converts [`PointerSample`] to [`ae_js_vm::HostPointerSample`].
#[must_use]
pub const fn to_vm_pointer_sample(sample: PointerSample) -> ae_js_vm::HostPointerSample {
    ae_js_vm::HostPointerSample {
        client_x: sample.x,
        client_y: sample.y,
        pressure: sample.pressure,
        tilt_x: sample.tilt_x,
        tilt_y: sample.tilt_y,
        twist: sample.twist,
    }
}
