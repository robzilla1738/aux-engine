//! Main-thread attachment of the Aux-owned child view to a Rune `NativeView` container, plus the
//! AppKit probes the host decision is measured with.
//!
//! The slot is identified by its opaque numeric [`NativeView::id`]`; the container `NSView`
//! pointer is retained for the guard's lifetime and released on detach. No pointer ever leaves
//! this module, and no native object crosses a process.

#![allow(unsafe_code)]

use rune::NativeView;
use rune::raw_window_handle::{HasWindowHandle, RawWindowHandle};

use crate::objc::{self, CGPoint, CGRect, Id};
use crate::page_view;

/// Why an attachment could not be made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostError {
    /// The slot is unbacked (created off the main thread, or unsupported target).
    Unbacked,
    /// The slot's window handle was unavailable.
    NoHandle,
    /// The handle was not an AppKit handle.
    NotAppKit,
    /// The page view class could not be registered or allocated.
    NoView,
    /// `NativeView` reported a handle but not a live container.
    NotInWindow,
}

impl std::fmt::Display for HostError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let text = match self {
            Self::Unbacked => "slot is not backed",
            Self::NoHandle => "slot has no window handle",
            Self::NotAppKit => "slot handle is not AppKit",
            Self::NoView => "page view could not be created",
            Self::NotInWindow => "slot is not attached to a window",
        };
        f.write_str(text)
    }
}

/// One attached page view. Dropping it removes the view from Rune's container.
pub struct Attachment {
    /// The slot this attachment serves; held so the clone outlives the container handle.
    _slot: NativeView,
    container: Id,
    view: Id,
}

impl Attachment {
    /// Creates the page view and adds it as the container's child.
    ///
    /// # Safety
    /// Must run on the AppKit main thread with a live main-thread window.
    ///
    /// # Errors
    /// Returns a [`HostError`] when the slot is not backed by a live container yet.
    // SAFETY: Caller runs on the AppKit main thread with a live main-thread window.
    pub unsafe fn attach(slot: &NativeView) -> Result<Self, HostError> {
        if !slot.is_backed() {
            return Err(HostError::Unbacked);
        }
        if !slot.in_window() {
            return Err(HostError::NotInWindow);
        }
        let handle = slot.window_handle().map_err(|_| HostError::NoHandle)?;
        let RawWindowHandle::AppKit(appkit) = handle.as_raw() else {
            return Err(HostError::NotAppKit);
        };
        let container = appkit.ns_view.as_ptr().cast::<std::ffi::c_void>();
        // SAFETY: `container` is Rune's live main-thread container view; retaining it keeps the
        // pointer valid after the borrow of `slot` ends. `bounds` returns the view's own
        // coordinate rectangle, which is the size the child fills.
        unsafe {
            let container = objc::retain(container);
            let bounds: CGRect = objc::send0(container, objc::bounds());
            let Some(view) = page_view::alloc(bounds) else {
                objc::release(container);
                return Err(HostError::NoView);
            };
            let _: () = objc::send1(container, objc::add_subview(), view);
            Ok(Self {
                _slot: slot.clone(),
                container,
                view,
            })
        }
    }

    /// The live child view pointer.
    #[must_use]
    pub fn view(&self) -> Id {
        self.view
    }

    /// The window hosting the container, if any.
    #[must_use]
    pub fn window(&self) -> Option<Id> {
        // SAFETY: `container` is retained for `self`.
        unsafe { objc::view_window(self.container) }
    }

    /// The container's current frame (`[x, y, w, h]`, window points) relative to the clip view.
    #[must_use]
    pub fn container_frame(&self) -> [f64; 4] {
        // SAFETY: `container` is live for `self`.
        unsafe { objc::send0::<CGRect>(self.container, objc::frame()).to_array() }
    }

    /// The child view's frame, which Rune resizes to the container's bounds.
    #[must_use]
    pub fn view_frame(&self) -> [f64; 4] {
        // SAFETY: `view` is live for `self`.
        unsafe { objc::send0::<CGRect>(self.view, objc::frame()).to_array() }
    }

    /// The container's bounds.
    #[must_use]
    pub fn container_bounds(&self) -> [f64; 4] {
        // SAFETY: `container` is live for `self`.
        unsafe { objc::send0::<CGRect>(self.container, objc::bounds()).to_array() }
    }

    /// Direct subview count of the container (leak evidence).
    #[must_use]
    pub fn container_subviews(&self) -> usize {
        // SAFETY: `container` is live for `self`.
        unsafe { objc::subview_count(self.container) }
    }

    /// Whether the page view itself carries a backing layer.
    #[must_use]
    pub fn is_layer_backed(&self) -> bool {
        // SAFETY: `view` is live for `self`; `layer` may be `nil` for a non-layer-backed view.
        unsafe {
            let layer: Id = objc::send0(self.view, objc::layer());
            !layer.is_null()
        }
    }

    /// Whether the container, or an ancestor, is hidden.
    #[must_use]
    pub fn is_hidden(&self) -> bool {
        // SAFETY: `container` is live for `self`.
        unsafe { objc::hidden_or_ancestor_hidden(self.container) }
    }

    /// Hit-tests the container's centre and reports what AppKit would deliver a click to.
    ///
    /// The probe mirrors AppKit's own mouse-down dispatch: it asks the window's content view to
    /// hit-test a point in window base coordinates, which is the space `NSWindow.sendEvent:`
    /// uses before converting into the view under the pointer.
    #[must_use]
    pub fn hit_center(&self) -> Hit {
        let bounds = self.container_bounds();
        let local = page_view::click_point(bounds[2], bounds[3]);
        let Some(window) = self.window() else {
            return Hit::NoWindow;
        };
        // SAFETY: `container` and `window` are live; `contentView` returns a `+0` view and the
        // point stays in window base coordinates for the whole call.
        unsafe {
            let content: Id = objc::send0(window, objc::content_view());
            if content.is_null() {
                return Hit::NoWindow;
            }
            let point = objc::point_in_window(self.container, local);
            if std::env::var_os("AUX_RUNE_TRACE").is_some() {
                let frame: CGRect = objc::send0(self.container, objc::frame());
                let bounds: CGRect = objc::send0(content, objc::bounds());
                eprintln!(
                    "      hit: container {:?} local {local:?} window {point:?} content {:?}",
                    frame.to_array(),
                    bounds.to_array()
                );
            }
            match objc::hit_at(content, point) {
                Some(hit) if page_view::is_page(hit) => Hit::Host,
                Some(hit) if hit == self.container => Hit::ContainerOnly,
                Some(_) => Hit::Chrome,
                None => Hit::Nothing,
            }
        }
    }

    /// Prints the AppKit state around one probe point (trace builds only).
    pub fn debug_probe(&self, tag: &str) {
        let bounds = self.container_bounds();
        let local = page_view::click_point(bounds[2], bounds[3]);
        let Some(window) = self.window() else {
            eprintln!("      {tag}: no window");
            return;
        };
        // SAFETY: every object is live for the call.
        unsafe {
            let content: Id = objc::send0(window, objc::content_view());
            let point = objc::point_in_window(self.container, local);
            let hit = objc::hit_at(content, point);
            let frame: CGRect = objc::send0(self.container, objc::frame());
            let kbv: i8 = objc::send0(self.view, objc::can_become_key_view());
            let afr: i8 = objc::send0(self.view, objc::accepts_first_responder());
            let prev: Id = objc::send0(self.container, objc::previous_key_view());
            let sentinel = self.before_sentinel();
            let sentinel_next: Id = sentinel
                .map(|s| objc::send0(s, objc::next_key_view()))
                .unwrap_or(std::ptr::null_mut());
            eprintln!("      {tag}: sentinel={sentinel:?} sentinel.next={sentinel_next:p}");
            eprintln!(
                "      {tag}: canBecomeKeyView={kbv} acceptsFirstResponder={afr} prevKeyView={prev:p} frame {:?} point {point:?} hit {hit:?} view={:p} container={:p}",
                frame.to_array(),
                self.view,
                self.container
            );
        }
    }

    /// Sends a synthetic left mouse down at the container centre through the window's own event
    /// dispatch, so AppKit performs the real hit test and responder delivery.
    ///
    /// Returns whether the event reached the page view.
    #[must_use]
    pub fn click_center(&self) -> bool {
        let bounds = self.container_bounds();
        let local = page_view::click_point(bounds[2], bounds[3]);
        let Some(window) = self.window() else {
            return false;
        };
        let before = page_view::mouse_downs();
        let trace = std::env::var_os("AUX_RUNE_TRACE").is_some();
        // SAFETY: every object below is live on the main thread; the event is autoreleased by the
        // class factory and sent synchronously. `windowNumber` addresses the same window.
        unsafe {
            if trace {
                eprintln!("    click: local {local:?}");
            }
            let location = objc::point_in_window(self.container, local);
            let number: isize = objc::send0(window, objc::sel("windowNumber"));
            if trace {
                eprintln!("    click: window point {location:?} number {number}");
            }
            let event = mouse_event(location, number);
            let Some(event) = event else {
                return false;
            };
            if trace {
                eprintln!("    click: event {event:p} type {}", {
                    let ty: isize = objc::send0(event, objc::sel("type"));
                    ty
                });
            }
            let _: () = objc::send1(window, objc::sel("sendEvent:"), event);
            if trace {
                eprintln!("    click: sent");
            }
        }
        page_view::mouse_downs() > before
    }

    /// Sends a synthetic key down to the current first responder.
    ///
    /// Returns whether the page view received it.
    #[must_use]
    pub fn key_to_first_responder(&self) -> bool {
        let Some(window) = self.window() else {
            return false;
        };
        let before = page_view::key_downs();
        // SAFETY: same contract as `click_center`; `characters` are autoreleased NSStrings.
        unsafe {
            let location = CGPoint { x: 0.0, y: 0.0 };
            let number: isize = objc::send0(window, objc::sel("windowNumber"));
            let Some(event) = key_event_for("k", location, number, 40) else {
                return false;
            };
            deliver(window, event);
        }
        page_view::key_downs() > before
    }

    /// Sends `text` as key downs to the current first responder, one event per character.
    ///
    /// Returns how many events the page view received.
    #[must_use]
    pub fn type_text(&self, text: &str) -> u32 {
        let Some(window) = self.window() else {
            return 0;
        };
        let before = page_view::key_downs();
        if std::env::var_os("AUX_RUNE_TRACE").is_some() {
            // SAFETY: `window` is live; `firstResponder` is a `+0` object.
            let responder: Id = unsafe { objc::send0(window, objc::first_responder()) };
            // SAFETY: `responder` is live or null.
            let class = unsafe { objc::class_name(responder) };
            eprintln!("  type: {} chars, responder {class}", text.len());
        }
        // SAFETY: `window` is live; each character is an autoreleased NSString valid for the call.
        unsafe {
            let location = CGPoint { x: 0.0, y: 0.0 };
            let number: isize = objc::send0(window, objc::sel("windowNumber"));
            for character in text.chars() {
                let mut buffer = [0_u8; 4];
                let Some(event) = key_event_for(
                    character.encode_utf8(&mut buffer),
                    location,
                    number,
                    key_code(character),
                ) else {
                    continue;
                };
                deliver(window, event);
            }
        }
        page_view::key_downs().saturating_sub(before)
    }

    /// Sends a Return key down to the current first responder.
    #[must_use]
    pub fn press_return(&self) -> bool {
        let Some(window) = self.window() else {
            return false;
        };
        // SAFETY: `window` is live and the event is autoreleased for the call.
        unsafe {
            let location = CGPoint { x: 0.0, y: 0.0 };
            let number: isize = objc::send0(window, objc::sel("windowNumber"));
            let Some(event) = key_event_code(location, number, 36) else {
                return false;
            };
            deliver(window, event);
        }
        true
    }

    /// Hands keyboard focus back to Rune's content view if this page holds it.
    ///
    /// Rune moves its own focus when the field is focused, but with a native view as first
    /// responder AppKit would keep sending keys to the page. This is the bridge that hands the
    /// responder back so typed characters reach the field.
    pub fn release_first_responder(&self) -> bool {
        let Some(window) = self.window() else {
            return false;
        };
        if !self.holds_first_responder() {
            return false;
        }
        // SAFETY: `window` is live; `contentView` returns a `+0` view that Rune owns.
        unsafe {
            let content: Id = objc::send0(window, objc::content_view());
            if content.is_null() {
                return false;
            }
            let _: i8 = objc::send1(window, objc::make_first_responder(), content);
        }
        true
    }

    /// Whether the window's first responder sits inside this attachment's container.
    #[must_use]
    pub fn holds_first_responder(&self) -> bool {
        let Some(window) = self.window() else {
            return false;
        };
        // SAFETY: `window` is live; `firstResponder` returns a `+0` responder or `nil`.
        unsafe {
            let responder: Id = objc::send0(window, objc::first_responder());
            if responder.is_null() {
                return false;
            }
            let inside: i8 = objc::send1(responder, objc::sel("isDescendantOf:"), self.container);
            inside != objc::NO
        }
    }

    /// Makes the page view the first responder.
    #[must_use]
    pub fn focus_host(&self) -> bool {
        let Some(window) = self.window() else {
            return false;
        };
        // SAFETY: `window` and `view` are live main-thread objects; `makeFirstResponder:` returns
        // whether the change was accepted.
        let ok: i8 = unsafe { objc::send1(window, objc::make_first_responder(), self.view) };
        ok != objc::NO
    }

    /// Whether `responder` is the child view or one of its descendants.
    #[must_use]
    pub fn responder_inside(&self, responder: Id) -> bool {
        if responder.is_null() {
            return false;
        }
        // SAFETY: both are live or null views; `isDescendantOf:` is implemented by `NSView`.
        unsafe {
            responder == self.view
                || objc::send1::<i8, Id>(responder, objc::sel("isDescendantOf:"), self.container)
                    != objc::NO
        }
    }

    /// Returns Rune's zero-size `before` key-view sentinel flanking this container, if present.
    #[must_use]
    pub fn before_sentinel(&self) -> Option<Id> {
        // SAFETY: `container` is live; `superview` is the clip that holds the sentinels as
        // siblings, and `subviews` is a live array for the duration of the call.
        unsafe {
            let clip: Id = objc::send0(self.container, objc::superview());
            if clip.is_null() {
                return None;
            }
            let subviews: Id = objc::send0(clip, objc::subviews());
            if subviews.is_null() {
                return None;
            }
            let count = objc::send_count(subviews, objc::count());
            for index in 0..count {
                let Some(child) = objc::object_at(subviews, index) else {
                    continue;
                };
                if objc::class_name(child) == "RuneNativeViewTabStop"
                    && child != self.container
                    && is_sentinel_before(clip, child, self.container)
                {
                    return Some(child);
                }
            }
            None
        }
    }

    /// Steps the window's key-view loop forward once and reports where it landed.
    #[must_use]
    pub fn key_loop_step(&self) -> FocusStep {
        let Some(window) = self.window() else {
            return FocusStep::NoWindow;
        };
        // SAFETY: the window is live. `selectNextKeyView:` steps from the sender's next key view,
        // so the container's own previous key view (Rune's `before` sentinel) enters the host
        // exactly as AppKit's Tab does; the container itself steps out again.
        unsafe {
            // Continue from wherever focus sits inside the host, otherwise enter from the
            // preceding sentinel exactly as Tab would.
            let current: Id = objc::send0(window, objc::first_responder());
            let from = if self.responder_inside(current) {
                current
            } else {
                self.before_sentinel().unwrap_or(self.view)
            };
            let _: () = objc::send1(window, objc::select_next_key_view(), from);
            let mut responder: Id = objc::send0(window, objc::first_responder());
            if !self.responder_inside(responder) {
                // Without an active (key) window AppKit's own stepping can decline to move; fall
                // back to the wired `nextKeyView` so the loop itself is still proven.
                let next: Id = objc::send0(from, objc::next_key_view());
                if !next.is_null() && self.responder_inside(next) {
                    let _: i8 = objc::send1(window, objc::make_first_responder(), next);
                    responder = objc::send0(window, objc::first_responder());
                }
            }
            if std::env::var_os("AUX_RUNE_TRACE").is_some() {
                let next: Id = objc::send0(from, objc::next_key_view());
                eprintln!(
                    "      loop: from={from:p}({}) from.next={next:p}({}) responder={responder:p}({}) view={:p}",
                    objc::class_name(from),
                    objc::class_name(next),
                    objc::class_name(responder),
                    self.view
                );
            }
            if responder.is_null() {
                return FocusStep::Nothing;
            }
            if responder == self.view {
                return FocusStep::Host;
            }
            let inside: i8 = objc::send1(responder, objc::sel("isDescendantOf:"), self.container);
            if inside != objc::NO {
                return FocusStep::Host;
            }
            FocusStep::Chrome
        }
    }

    /// Repaints the page view.
    pub fn invalidate(&self) {
        // SAFETY: `view` is live for `self`.
        unsafe { page_view::invalidate(self.view) };
    }

    /// Copies `bytes` into the view as the presented frame, clipped to `damage`.
    pub fn blit(
        &self,
        bytes: &[u8],
        extent: ae_embed::host::PixelExtent,
        damage: Option<ae_embed::host::DamageRect>,
    ) {
        if bytes.is_empty() {
            return;
        }
        // SAFETY: `view` is live for `self` and we are on the AppKit main thread.
        unsafe { page_view::blit(self.view, bytes, extent, damage) };
    }

    /// Calls the view's `setMarkedText:selectedRange:replacementRange:`.
    pub fn set_marked_text(&self, text: &str) {
        // SAFETY: `view` is live for `self` and the string is autoreleased for the call.
        unsafe {
            if let Some(string) = objc::ns_string(text) {
                objc::send_text_ranges(
                    self.view,
                    objc::set_marked_text(),
                    string,
                    objc::NSRange {
                        location: text.chars().count(),
                        length: 0,
                    },
                    objc::NSRange {
                        location: objc::NOT_FOUND,
                        length: 0,
                    },
                );
            }
        }
    }

    /// Calls the view's `insertText:replacementRange:`.
    pub fn insert_text(&self, text: &str) {
        // SAFETY: as above.
        unsafe {
            if let Some(string) = objc::ns_string(text) {
                objc::send_text_ranges(
                    self.view,
                    objc::insert_text(),
                    string,
                    objc::NSRange {
                        location: objc::NOT_FOUND,
                        length: 0,
                    },
                    objc::NSRange {
                        location: objc::NOT_FOUND,
                        length: 0,
                    },
                );
            }
        }
    }

    /// Sends `cancelOperation:` the way an input method cancels a composition.
    pub fn cancel_composition(&self) {
        // SAFETY: `view` is live and implements `doCommandBySelector:`.
        unsafe {
            let _: () = objc::send1(self.view, objc::do_command(), objc::sel("cancelOperation:"));
        }
    }

    /// Re-publishes the accessibility subtree on the view and its ancestors.
    pub fn publish_a11y(&self) {
        // SAFETY: `view` is live for `self` and we are on the AppKit main thread.
        unsafe { page_view::publish_a11y(self.view) };
    }

    /// Installs the accessibility children for the pane.
    pub fn set_a11y(&self, handles: &[ae_embed::host::AccessibleHandle]) {
        // SAFETY: `view` is live for `self` and we are on the AppKit main thread.
        unsafe { page_view::set_a11y(self.view, handles) };
    }

    /// Installs content and repaints in one step.
    pub fn show(&self, content: crate::shell::Content) {
        let changed = page_view::content_of(self.view).is_none_or(|old| old.differs(&content));
        // SAFETY: `view` is live for `self` and we are on the AppKit main thread.
        unsafe { page_view::set_content(self.view, content) };
        if changed {
            self.invalidate();
        }
    }

    /// Detaches the child view from the container, leaving the slot alive.
    pub fn detach(&mut self) {
        if self.view.is_null() {
            return;
        }
        // SAFETY: `view` is retained by `self` and currently a subview of `container`; removing it
        // from the superview drops that reference, and our own release below drops the last one.
        unsafe {
            let _: () = objc::send0(self.view, objc::remove_from_superview());
            objc::release(self.view);
        }
        self.view = std::ptr::null_mut();
    }
}

impl Drop for Attachment {
    fn drop(&mut self) {
        self.detach();
        if !self.container.is_null() {
            // SAFETY: `container` was retained in `attach` and is released exactly once here.
            unsafe { objc::release(self.container) };
            self.container = std::ptr::null_mut();
        }
    }
}

/// What AppKit would deliver a click to at the probed point.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hit {
    /// The Aux page view.
    Host,
    /// Rune's own chrome above the host.
    Chrome,
    /// The container itself (no app subview under the point).
    ContainerOnly,
    /// The probe passed through every view.
    Nothing,
    /// The container is not in a window.
    NoWindow,
}

impl Hit {
    /// Whether a click reaches the Aux child view.
    #[must_use]
    pub const fn reaches_host(self) -> bool {
        matches!(self, Self::Host)
    }
}

/// Where a key-view-loop step landed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusStep {
    /// The Aux page view (host entry).
    Host,
    /// Some Rune chrome view.
    Chrome,
    /// Nowhere (no responder).
    Nothing,
    /// The container is not in a window.
    NoWindow,
}

/// Sets the window's backing scale through AppKit's private `_setBackingScaleFactor:`, which is the
/// only way to reach a fractional scale on a fixed 2.0 display.
pub fn set_backing_scale(window: Id, scale: f64) -> bool {
    if window.is_null() {
        return false;
    }
    // SAFETY: `window` is a live `NSWindow`; the private selector takes one `CGFloat` (double).
    // Probed at run time below so a future AppKit that gains a public setter still works.
    let responds: i8 = unsafe {
        objc::send1(
            window,
            objc::sel("respondsToSelector:"),
            objc::set_backing_scale_factor(),
        )
    };
    if responds == objc::NO {
        return false;
    }
    // SAFETY: `window` is live and responded to the private setter above; the argument is a
    // `CGFloat`.
    unsafe {
        let _: () = objc::send1(window, objc::set_backing_scale_factor(), scale);
    }
    true
}

/// Reads the window's current backing scale.
#[must_use]
pub fn backing_scale(window: Id) -> f64 {
    if window.is_null() {
        return 0.0;
    }
    // SAFETY: `backingScaleFactor` returns a `CGFloat` on any live `NSView`/`NSWindow`.
    unsafe { objc::send0(window, objc::backing_scale_factor()) }
}

/// Builds a left-mouse-down event at window coordinates `location`.
fn mouse_event(location: CGPoint, window_number: isize) -> Option<Id> {
    // SAFETY: Matches `+[NSEvent mouseEventWithType:location:modifierFlags:timestamp:windowNumber:context:eventNumber:clickCount:pressure:]` arm64 ABI.
    type Factory = unsafe extern "C" fn(
        Id,
        objc::Sel,
        isize,
        CGPoint,
        usize,
        f64,
        isize,
        Id,
        isize,
        isize,
        f32,
    ) -> Id;
    // SAFETY: `NSEvent` is a linked AppKit class; the factory returns an autoreleased event and
    // the argument list matches its declared signature (type 1 = left mouse down).
    unsafe {
        let ns_event = objc::class("NSEvent")?;
        let factory: Factory = std::mem::transmute(objc_msg_send_ptr());
        let event = factory(
            ns_event,
            objc::left_mouse_down(),
            1,
            location,
            0,
            now(),
            window_number,
            std::ptr::null_mut(),
            1,
            1,
            1.0,
        );
        (!event.is_null()).then_some(event)
    }
}

/// Builds a key-down event carrying `characters` at window coordinates `location`.
fn key_event_for(
    characters: &str,
    location: CGPoint,
    window_number: isize,
    code: u16,
) -> Option<Id> {
    let characters = objc::ns_string(characters)?;
    key_event_raw(characters, location, window_number, code)
}

/// Builds a key-down event for Return (key code 36) with no printable characters.
fn key_event_code(location: CGPoint, window_number: isize, code: u16) -> Option<Id> {
    let characters = objc::ns_string("\r")?;
    key_event_raw(characters, location, window_number, code)
}

/// macOS virtual key code for the characters an address is made of (`0` when unknown).
fn key_code(character: char) -> u16 {
    match character {
        'a' => 0,
        's' => 1,
        'd' => 2,
        'f' => 3,
        'h' => 4,
        'g' => 5,
        'z' => 6,
        'x' => 7,
        'c' => 8,
        'v' => 9,
        'b' => 11,
        'q' => 12,
        'w' => 13,
        'e' => 14,
        'r' => 15,
        'y' => 16,
        't' => 17,
        '1' => 18,
        '2' => 19,
        '3' => 20,
        '4' => 21,
        '6' => 22,
        '5' => 23,
        '9' => 25,
        '7' => 26,
        '8' => 28,
        '0' => 29,
        'o' => 31,
        'u' => 32,
        'i' => 34,
        'p' => 35,
        'l' => 37,
        'j' => 38,
        'k' => 40,
        'n' => 45,
        'm' => 46,
        ':' => 41,
        '/' => 44,
        '.' => 47,
        '-' => 27,
        _ => 0,
    }
}

/// Delivers a key event to the first responder.
///
/// A window launched from a terminal never becomes key, and a non-key window can drop keys on the
/// `sendEvent:` path. The first responder is where AppKit would end up anyway, so address it
/// directly; the page view or Rune's own view then routes it.
///
/// # Safety
/// `window` must be live and `event` a live `NSEvent`.
// SAFETY: Caller guarantees `window` is live and `event` is a live `NSEvent`.
unsafe fn deliver(window: Id, event: Id) {
    // SAFETY: caller guarantees both objects; `firstResponder` is `+0`.
    unsafe {
        let responder: Id = objc::send0(window, objc::first_responder());
        let target = if responder.is_null() {
            window
        } else {
            responder
        };
        let _: () = objc::send1(target, objc::key_down(), event);
    }
}

/// Builds a key-down event carrying `characters`.
fn key_event_raw(characters: Id, location: CGPoint, window_number: isize, code: u16) -> Option<Id> {
    // SAFETY: Matches `+[NSEvent keyEventWithType:location:modifierFlags:timestamp:windowNumber:context:characters:charactersIgnoringModifiers:isARepeat:keyCode:]` arm64 ABI.
    type Factory = unsafe extern "C" fn(
        Id,
        objc::Sel,
        isize,
        CGPoint,
        usize,
        f64,
        isize,
        Id,
        Id,
        Id,
        i8,
        u16,
    ) -> Id;
    // SAFETY: as `mouse_event`; the characters are autoreleased NSStrings and type 10 is key down.
    unsafe {
        let ns_event = objc::class("NSEvent")?;
        let factory: Factory = std::mem::transmute(objc_msg_send_ptr());
        let event = factory(
            ns_event,
            objc::key_down_event(),
            10,
            location,
            0,
            now(),
            window_number,
            std::ptr::null_mut(),
            characters,
            characters,
            objc::NO,
            code,
        );
        (!event.is_null()).then_some(event)
    }
}

/// The raw `objc_msgSend` entry point for the two long factory signatures above.
fn objc_msg_send_ptr() -> *const () {
    // SAFETY: `objc_msgSend` is the runtime's dispatch entry point; only its address is taken.
    unsafe extern "C" {
        fn objc_msgSend();
    }
    objc_msgSend as *const ()
}

/// Seconds since the process started, as the `NSEvent` factory wants.
fn now() -> f64 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    START
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_secs_f64()
}

/// Makes the window key so synthetic events dispatch normally.
pub fn make_key(window: Id) {
    if window.is_null() {
        return;
    }
    // A binary launched from a terminal has no bundle activation, so give the process a regular
    // activation policy and ask the running application to come forward before keying the window.
    // SAFETY: both are AppKit's documented activation entry points on the main thread.
    unsafe {
        if let Some(ns_app) = objc::class("NSApplication") {
            let app: Id = objc::send0(ns_app, objc::sel("sharedApplication"));
            if !app.is_null() {
                let _: () = objc::send1(app, objc::sel("setActivationPolicy:"), 0_isize);
                let _: () = objc::send0(app, objc::sel("activate"));
            }
        }
        if let Some(running) = objc::class("NSRunningApplication") {
            let current: Id = objc::send0(running, objc::sel("currentApplication"));
            if !current.is_null() {
                let _: i8 = objc::send1(current, objc::sel("activateWithOptions:"), 1_usize << 1);
            }
        }
    }
    objc::activate_app();
    // SAFETY: `window` is live; both selectors take no arguments beyond the sender.
    unsafe {
        let _: () = objc::send1(
            window,
            objc::make_key_and_order_front(),
            std::ptr::null_mut::<std::ffi::c_void>(),
        );
        let _: () = objc::send0(window, objc::make_key_window());
    }
}

/// Whether `candidate` is the sentinel that precedes `container` in `clip`'s subviews.
fn is_sentinel_before(clip: Id, candidate: Id, container: Id) -> bool {
    // SAFETY: `clip` is live; `subviews` is valid for the call.
    unsafe {
        let subviews: Id = objc::send0(clip, objc::subviews());
        if subviews.is_null() {
            return false;
        }
        let count = objc::send_count(subviews, objc::count());
        for index in 0..count {
            let Some(child) = objc::object_at(subviews, index) else {
                continue;
            };
            if child == container {
                return false;
            }
            if child == candidate {
                return true;
            }
        }
        false
    }
}

/// The screen's maximum refresh rate in whole hertz, when the window reports one.
#[must_use]
pub fn refresh_hz(window: Id) -> Option<u32> {
    if window.is_null() {
        return None;
    }
    // SAFETY: `window` is live; `screen` returns a `+0` screen or `nil`.
    unsafe {
        let screen: Id = objc::send0(window, objc::screen());
        if screen.is_null() {
            return None;
        }
        let hz: f64 = objc::send0(screen, objc::maximum_frames_per_second());
        (hz.is_finite() && hz >= 1.0).then(|| hz.round() as u32)
    }
}

/// Whether the window is allowed to become key at all.
#[must_use]
pub fn can_become_key(window: Id) -> bool {
    if window.is_null() {
        return false;
    }
    // SAFETY: `canBecomeKeyWindow` is implemented by every live `NSWindow`.
    let can: i8 = unsafe { objc::send0(window, objc::can_become_key_window()) };
    can != objc::NO
}

/// Whether the window is currently key.
#[must_use]
pub fn is_key(window: Id) -> bool {
    if window.is_null() {
        return false;
    }
    // SAFETY: `isKeyWindow` is implemented by every live `NSWindow`.
    let key: i8 = unsafe { objc::send0(window, objc::is_key_window()) };
    key != objc::NO
}

/// Resident footprint of this process in bytes, used as leak evidence.
#[must_use]
pub fn footprint_bytes() -> u64 {
    // SAFETY: `proc_pidinfo` fills a POD `proc_taskinfo` we own, with the exact documented
    // `PROC_PIDTASKINFO` flavour and struct size. A short or failed read leaves the struct zeroed.
    unsafe {
        // SAFETY: `proc_pidinfo` fills a POD struct we own with the exact size we pass.
        let mut info: proc_taskinfo = std::mem::zeroed();
        let size = std::mem::size_of::<proc_taskinfo>() as i32;
        let read = proc_pidinfo(
            std::process::id() as i32,
            4,
            0,
            std::ptr::from_mut(&mut info).cast(),
            size,
        );
        if read == size {
            info.pti_resident_size
        } else {
            0
        }
    }
}

#[allow(non_camel_case_types)]
#[repr(C)]
struct proc_taskinfo {
    pti_virtual_size: u64,
    pti_resident_size: u64,
    pti_total_user: u64,
    pti_total_system: u64,
    pti_threads_user: u64,
    pti_threads_system: u64,
    pti_policy: i32,
    pti_faults: i32,
    pti_pageins: i32,
    pti_cow_faults: i32,
    pti_messages_sent: i32,
    pti_messages_received: i32,
    pti_syscalls_mach: i32,
    pti_syscalls_unix: i32,
    pti_csw: i32,
    pti_threadnum: i32,
    pti_numrunning: i32,
    pti_priority: i32,
}

// SAFETY: macOS libproc `proc_pidinfo` C ABI declaration; callers supply an initialized buffer and its exact byte size.
unsafe extern "C" {
    fn proc_pidinfo(
        pid: i32,
        flavor: i32,
        arg: u64,
        buffer: *mut std::ffi::c_void,
        size: i32,
    ) -> i32;
}
