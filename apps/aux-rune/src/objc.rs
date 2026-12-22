//! Minimal, audited Objective-C runtime and AppKit shims.
//!
//! Everything here is the count of message sends this diagnostic host needs; Rune's own
//! `rune_objc` crate is internal to the pinned dependency and is not re-exported, so the host
//! adapter carries its own thin layer. Only raw pointers and `u64` IDs cross this module: an
//! opaque pointer is never stored in a slot ID.
//!
//! Every `unsafe` block states a `// SAFETY:` proof for the pointer, selector and ABI it uses.
//! Selectors are registered once by name, results that are `+0` (borrowed) never outlive the
//! caller, and the only retained objects are the ones [`crate::host`] explicitly balances.

#![allow(unsafe_code)]

use std::ffi::c_void;
use std::mem;
use std::sync::OnceLock;

/// Any Objective-C object pointer (`id`).
pub type Id = *mut c_void;
/// Any Objective-C selector (`SEL`), as returned by `sel_registerName`.
pub type Sel = *mut c_void;
/// Any Objective-C method implementation (`IMP`).
// SAFETY: Objective-C method implementation (`IMP`) function-pointer type; callers must match the selector's concrete signature before invocation.
pub type Imp = unsafe extern "C-unwind" fn();
/// Core Graphics point (double precision on every 64-bit AppKit build).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CGPoint {
    pub x: f64,
    pub y: f64,
}
/// Core Graphics size.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CGSize {
    pub width: f64,
    pub height: f64,
}
/// Core Graphics rectangle.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CGRect {
    pub origin: CGPoint,
    pub size: CGSize,
}

impl CGRect {
    /// Builds a rectangle from `[x, y, width, height]` points.
    #[must_use]
    pub const fn new(rect: [f64; 4]) -> Self {
        Self {
            origin: CGPoint {
                x: rect[0],
                y: rect[1],
            },
            size: CGSize {
                width: rect[2],
                height: rect[3],
            },
        }
    }

    /// Returns the rectangle as `[x, y, width, height]` points.
    #[must_use]
    pub const fn to_array(self) -> [f64; 4] {
        [
            self.origin.x,
            self.origin.y,
            self.size.width,
            self.size.height,
        ]
    }
}

/// `YES`, spelled out so call sites stay readable.
pub const YES: i8 = 1;
/// `NO`.
pub const NO: i8 = 0;

// SAFETY: Objective-C runtime and AppKit C ABI declarations; callers uphold liveness, NUL-termination, and ABI contracts.
unsafe extern "C" {
    fn objc_msgSend();
    fn objc_msgSendSuper();
    fn objc_getClass(name: *const i8) -> Id;
    fn objc_allocateClassPair(superclass: Id, name: *const i8, extra: usize) -> Id;
    fn objc_registerClassPair(class: Id);
    fn class_addMethod(class: Id, sel: Sel, imp: Imp, types: *const i8) -> i8;
    fn sel_registerName(name: *const i8) -> Sel;
    fn objc_retain(obj: Id) -> Id;
    fn object_getClass(obj: Id) -> Id;
    fn class_getName(class: Id) -> *const i8;
    fn objc_release(obj: Id);
    fn NSRectFill(rect: CGRect);
    static NSApp: Id;
}

/// `objc_super` as the runtime lays it out: the receiver and the class to start lookup at.
#[repr(C)]
struct ObjcSuper {
    receiver: Id,
    superclass: Id,
}

/// Cache of `sel_registerName` results. Selectors are process-global and never freed.
macro_rules! selectors {
    ($($name:ident => $sel:literal),* $(,)?) => {
        $(
            /// Returns the cached selector for this name.
            #[must_use]
            #[allow(dead_code)]
            pub fn $name() -> Sel {
                static SEL: OnceLock<usize> = OnceLock::new();
                let raw = *SEL.get_or_init(|| {
                    // SAFETY: every literal below is a NUL-terminated C string with static
                    // lifetime; `sel_registerName` interns it for the process.
                    unsafe { sel_registerName(concat!($sel, "\0").as_ptr().cast()) as usize }
                });
                raw as Sel
            }
        )*
    };
}

selectors! {
    alloc => "alloc",
    init => "init",
    init_with_frame => "initWithFrame:",
    frame => "frame",
    bounds => "bounds",
    set_frame => "setFrame:",
    set_frame_size => "setFrameSize:",
    set_hidden => "setHidden:",
    is_hidden => "isHidden",
    is_hidden_or_has_hidden_ancestor => "isHiddenOrHasHiddenAncestor",
    set_needs_display => "setNeedsDisplay:",
    set_wants_layer => "setWantsLayer:",
    layer => "layer",
    sublayers => "sublayers",
    superview => "superview",
    subviews => "subviews",
    add_subview => "addSubview:",
    remove_from_superview => "removeFromSuperview",
    window => "window",
    content_view => "contentView",
    hit_test => "hitTest:",
    make_first_responder => "makeFirstResponder:",
    first_responder => "firstResponder",
    select_next_key_view => "selectNextKeyView:",
    next_key_view => "nextKeyView",
    can_become_key_view => "canBecomeKeyView",
    make_key_and_order_front => "makeKeyAndOrderFront:",
    activate_ignoring_other_apps => "activateIgnoringOtherApps:",
    is_key_window => "isKeyWindow",
    can_become_key_window => "canBecomeKeyWindow",
    previous_key_view => "previousKeyView",
    convert_point_to_view => "convertPoint:toView:",
    convert_rect_to_view => "convertRect:toView:",
    convert_rect_to_screen_sel => "convertRectToScreen:",
    utf8_string => "UTF8String",
    count => "count",
    object_at_index => "objectAtIndex:",
    dealloc => "dealloc",
    is_flipped => "isFlipped",
    draw_rect => "drawRect:",
    mouse_down => "mouseDown:",
    key_down => "keyDown:",
    accepts_first_responder => "acceptsFirstResponder",
    accepts_first_mouse => "acceptsFirstMouse:",
    make_key_window => "makeKeyWindow",
    set_fill => "setFill",
    set_backing_scale_factor => "_setBackingScaleFactor:",
    backing_scale_factor => "backingScaleFactor",
    system_orange_color => "systemOrangeColor",
    system_teal_color => "systemTealColor",
    window_background_color => "windowBackgroundColor",
    number_with_double => "numberWithDouble:",
    left_mouse_down => "mouseEventWithType:location:modifierFlags:timestamp:windowNumber:context:eventNumber:clickCount:pressure:",
    key_down_event => "keyEventWithType:location:modifierFlags:timestamp:windowNumber:context:characters:charactersIgnoringModifiers:isARepeat:keyCode:",
    string_with_utf8 => "stringWithUTF8String:",
    mutable_dictionary => "dictionary",
    set_object_for_key => "setObject:forKey:",
    draw_at_point => "drawAtPoint:withAttributes:",
    system_font => "systemFontOfSize:",
    bold_system_font => "boldSystemFontOfSize:",
    system_monospaced_font => "monospacedSystemFontOfSize:weight:",
    white_color => "whiteColor",
    secondary_label_color => "secondaryLabelColor",
    system_red_color => "systemRedColor",
    system_green_color => "systemGreenColor",
    set_line_width => "setLineWidth:",
    calibrated_rgb => "colorWithCalibratedRed:green:blue:alpha:",
    set_needs_display_in_rect => "setNeedsDisplayInRect:",
    set_marked_text => "setMarkedText:selectedRange:replacementRange:",
    insert_text => "insertText:replacementRange:",
    has_marked_text => "hasMarkedText",
    marked_range => "markedRange",
    selected_range => "selectedRange",
    do_command => "doCommandBySelector:",
    first_rect_for_range => "firstRectForCharacterRange:actualRange:",
    valid_attributes => "validAttributesForMarkedText",
    accessibility_children => "accessibilityChildren",
    accessibility_help => "accessibilityHelp",
    accessibility_title => "accessibilityTitle",
    accessibility_parent => "accessibilityParent",
    accessibility_frame => "accessibilityFrame",
    accessibility_role_description => "accessibilityRoleDescription",
    accessibility_set_override => "accessibilitySetOverrideValue:forAttribute:",
    accessibility_children_attribute => "accessibilityChildren",
    array_with_objects => "arrayWithObjects:count:",
    number_with_unsigned => "numberWithUnsignedLongLong:",
    accessibility_role => "accessibilityRole",
    accessibility_label => "accessibilityLabel",
    accessibility_ignored => "accessibilityIsIgnored",
    a11y_element => "accessibilityElementWithRole:frame:label:parent:",
    current_context => "currentContext",
    screen => "screen",
    maximum_frames_per_second => "maximumFramesPerSecond",
    cg_context => "CGContext",
}

/// Returns a selector by name.
///
/// Slower than the [`selectors!`] cache; use it for one-off selectors in probes.
#[must_use]
pub fn sel(name: &str) -> Sel {
    let name = std::ffi::CString::new(name).unwrap_or_default();
    // SAFETY: `name` is NUL-terminated for the duration of the call; interning is idempotent.
    unsafe { sel_registerName(name.as_ptr().cast()) }
}

/// Returns a class by Objective-C name, or `None` when it is not linked.
#[must_use]
pub fn class(name: &str) -> Option<Id> {
    let name = c_string(name);
    // SAFETY: `name` is NUL-terminated for the duration of the call; `objc_getClass` never throws.
    let class = unsafe { objc_getClass(name.as_ptr()) };
    (!class.is_null()).then_some(class)
}

/// NUL-terminates `name` for the C runtime.
fn c_string(name: &str) -> std::ffi::CString {
    std::ffi::CString::new(name).unwrap_or_default()
}

/// Sends `sel` to `obj` with no arguments.
///
/// # Safety
/// `obj` must be a live instance responding to `sel`, and `R` must be the message's real ABI
/// return type (`()` for a void message).
// SAFETY: Caller guarantees `obj` is a live instance responding to `sel` and `R` matches the message's ABI return type.
pub unsafe fn send0<R>(obj: Id, sel: Sel) -> R {
    // SAFETY: caller guarantees the object, selector and ABI; `objc_msgSend` is the documented
    // dispatch entry point and every argument after the selector is register-passed on arm64.
    let msg: unsafe extern "C-unwind" fn(Id, Sel) -> R = unsafe {
        mem::transmute::<*const (), unsafe extern "C-unwind" fn(Id, Sel) -> R>(
            objc_msgSend as *const (),
        )
    };
    // SAFETY: caller upheld the object, selector and ABI contract.
    unsafe { msg(obj, sel) }
}

/// Sends `sel` to `obj` with one pointer-sized argument.
///
/// # Safety
/// As [`send0`]; `a` must match the selector's argument ABI.
pub unsafe fn send1<R, A>(obj: Id, sel: Sel, a: A) -> R {
    // SAFETY: caller guarantees the object, selector and argument ABI.
    let msg: unsafe extern "C-unwind" fn(Id, Sel, A) -> R = unsafe {
        mem::transmute::<*const (), unsafe extern "C-unwind" fn(Id, Sel, A) -> R>(
            objc_msgSend as *const (),
        )
    };
    // SAFETY: caller upheld the object, selector and argument contract.
    unsafe { msg(obj, sel, a) }
}

/// Sends a `CGRect`-taking selector.
///
/// # Safety
/// As [`send0`]. Used for `setFrame:` and `hitTest:`-style geometry messages.
pub unsafe fn send_rect<R>(obj: Id, sel: Sel, rect: CGRect) -> R {
    // SAFETY: caller guarantees the object and selector; `CGRect` is passed by value in
    // registers, which is the documented SysV/arm64 ABI for a two-double aggregate.
    let msg: unsafe extern "C-unwind" fn(Id, Sel, CGRect) -> R = unsafe {
        mem::transmute::<*const (), unsafe extern "C-unwind" fn(Id, Sel, CGRect) -> R>(
            objc_msgSend as *const (),
        )
    };
    // SAFETY: caller upheld the object and selector contract; `CGRect` is register-passed.
    unsafe { msg(obj, sel, rect) }
}

/// Sends a `CGPoint`-taking selector.
///
/// # Safety
/// As [`send0`].
pub unsafe fn send_point<R>(obj: Id, sel: Sel, point: CGPoint) -> R {
    // SAFETY: caller guarantees the object and selector; `CGPoint` is register-passed.
    let msg: unsafe extern "C-unwind" fn(Id, Sel, CGPoint) -> R = unsafe {
        mem::transmute::<*const (), unsafe extern "C-unwind" fn(Id, Sel, CGPoint) -> R>(
            objc_msgSend as *const (),
        )
    };
    // SAFETY: caller upheld the object and selector contract; `CGPoint` is register-passed.
    unsafe { msg(obj, sel, point) }
}

/// Returns the Objective-C class name of `obj`, or an empty string.
///
/// # Safety
/// `obj` must be a live Objective-C object.
#[must_use]
pub unsafe fn class_name(obj: Id) -> String {
    if obj.is_null() {
        return String::new();
    }
    // SAFETY: `object_getClass` accepts any live object and `class_getName` returns a static
    // NUL-terminated string that outlives the call.
    unsafe {
        let class = object_getClass(obj);
        if class.is_null() {
            return String::new();
        }
        let name = class_getName(class);
        if name.is_null() {
            return String::new();
        }
        std::ffi::CStr::from_ptr(name)
            .to_string_lossy()
            .into_owned()
    }
}

/// Retains `obj` and returns it.
///
/// # Safety
/// `obj` must be a live Objective-C object.
// SAFETY: Caller guarantees `obj` is a live Objective-C object.
pub unsafe fn retain(obj: Id) -> Id {
    // SAFETY: caller guarantees liveness; `objc_retain` returns its argument.
    unsafe { objc_retain(obj) }
}

/// Releases `obj`.
///
/// # Safety
/// `obj` must be a live object this caller owns one reference of.
pub unsafe fn release(obj: Id) {
    // SAFETY: caller guarantees a balanced owned reference.
    unsafe { objc_release(obj) }
}

/// Allocates and initializes an instance of `class` with `frame`.
///
/// Returns an owned (`+1`) instance, or `None` when allocation or initialization fails.
#[must_use]
pub fn alloc_init(class: Id, frame: CGRect) -> Option<Id> {
    // SAFETY: `class` is a registered Objective-C class; `alloc` + `initWithFrame:` follow the
    // documented two-step creation contract and `initWithFrame:` is the designated initializer
    // for `NSView` and its subclasses. A `nil` result is returned as `None`.
    unsafe {
        let obj: Id = send0(class, alloc());
        if obj.is_null() {
            return None;
        }
        let obj: Id = send_rect(obj, init_with_frame(), frame);
        (!obj.is_null()).then_some(obj)
    }
}

/// Creates a new `NSView` subclass named `name` deriving from `NSView` with `ivars` pointer-sized
/// instance variables, registering `methods`.
///
/// `methods` entries carry `(selector, implementation, type encoding)`. Returns the registered
/// class, or an existing one when this process already created it.
#[must_use]
pub fn register_subclass(
    name: &'static str,
    ivars: &[&'static str],
    methods: &[(Sel, Imp, &'static str)],
) -> Option<Id> {
    if let Some(existing) = class(name) {
        return Some(existing);
    }
    let superclass = class("NSView")?;
    let c_name = c_string(name);
    // SAFETY: `c_name` is NUL-terminated for the duration of the call, `superclass` is the live
    // `NSView` class, and the pair is registered exactly once per process.
    unsafe {
        let subclass = objc_allocateClassPair(superclass, c_name.as_ptr(), 0);
        if subclass.is_null() {
            return None;
        }
        for ivar in ivars {
            // Encodings are pointer-sized object/struct pointers: `^v` is one word.
            let added = class_add_ivar(subclass, ivar);
            if !added {
                objc_registerClassPair(subclass);
                return class(name);
            }
        }
        for (sel, imp, types) in methods {
            let types = types.as_ptr().cast();
            let _ = class_addMethod(subclass, *sel, *imp, types);
        }
        objc_registerClassPair(subclass);
        class(name)
    }
}

// SAFETY: Objective-C runtime `class_addIvar` C ABI declaration; callers pass an unregistered class pair and NUL-terminated names.
unsafe extern "C" {
    #[link_name = "class_addIvar"]
    fn class_add_ivar_raw(
        class: Id,
        name: *const i8,
        size: usize,
        align: u8,
        types: *const i8,
    ) -> i8;
}

/// Adds one pointer-sized, pointer-aligned instance variable named `name` (no `_` prefix is
/// added, matching `class_addIvar`).
fn class_add_ivar(class: Id, name: &'static str) -> bool {
    // SAFETY: `class` is an unregistered pair under construction; the name is NUL-terminated.
    let name = c_string(name);
    // SAFETY: `class` is a pair under construction, `name` is NUL-terminated and `^v` is the
    // correct encoding for one pointer-sized, pointer-aligned slot.
    let added = unsafe { class_add_ivar_raw(class, name.as_ptr(), 8, 3, c"^v".as_ptr()) };
    added == YES
}

/// Fills `rect` with the current fill colour.
pub fn fill_rect(rect: CGRect) {
    // SAFETY: `NSRectFill` only paints into the current AppKit graphics context.
    unsafe { NSRectFill(rect) }
}

/// Calls `super`'s implementation of a void, argument-less selector.
///
/// # Safety
/// `obj` must be a live instance whose class derives from `superclass`, and `superclass` must
/// actually implement `sel`.
pub unsafe fn send_super_void(obj: Id, superclass: Id, sel: Sel) {
    let mut sup = ObjcSuper {
        receiver: obj,
        superclass,
    };
    // SAFETY: caller guarantees the superclass relationship; `objc_msgSendSuper` takes the
    // `objc_super` record by pointer as its first argument.
    let msg: unsafe extern "C-unwind" fn(*mut ObjcSuper, Sel) = unsafe {
        mem::transmute::<*const (), unsafe extern "C-unwind" fn(*mut ObjcSuper, Sel)>(
            objc_msgSendSuper as *const (),
        )
    };
    // SAFETY: caller upheld the superclass relationship and selector contract.
    unsafe { msg(&mut sup, sel) }
}

/// Activates the process so synthetic window events are delivered to a key window.
pub fn activate_app() {
    // SAFETY: `NSApp` is AppKit's process-global application instance once `NSApplicationMain`
    // (here: Rune's window loop) is running.
    unsafe {
        let app = NSApp;
        if !app.is_null() {
            let _: () = send1(app, activate_ignoring_other_apps(), YES);
        }
    }
}

/// Reads an `NSUInteger`-returning getter such as `count`.
///
/// # Safety
/// `obj` must be a live object whose `sel` returns `NSUInteger`.
// SAFETY: Caller guarantees `obj` is a live object whose `sel` returns `NSUInteger`.
pub unsafe fn send_count(obj: Id, sel: Sel) -> usize {
    // SAFETY: caller guaranteed the object and an `NSUInteger`-returning selector.
    unsafe { send0::<usize>(obj, sel) }
}

/// Returns element `index` of an `NSArray`-like object, or `None` past the end.
///
/// # Safety
/// `array` must be a live `NSArray`-like object.
#[allow(dead_code)]
pub unsafe fn object_at(array: Id, index: usize) -> Option<Id> {
    // SAFETY: caller guarantees liveness; `objectAtIndex:` returns a `+0` element that stays
    // valid while `array` does.
    let obj: Id = unsafe { send1(array, object_at_index(), index) };
    (!obj.is_null()).then_some(obj)
}

/// Counts the direct subviews of `view`.
///
/// # Safety
/// `view` must be a live `NSView`.
pub unsafe fn subview_count(view: Id) -> usize {
    if view.is_null() {
        return 0;
    }
    // SAFETY: `subviews` returns a live `NSArray` for the duration of the call.
    unsafe {
        // SAFETY: caller guaranteed a live `NSView`; `subviews` returns a live array.
        let subviews: Id = send0(view, subviews());
        if subviews.is_null() {
            0
        } else {
            send_count(subviews, count())
        }
    }
}

/// Returns the `NSWindow` currently hosting `view`, or `None`.
///
/// # Safety
/// `view` must be a live `NSView`.
// SAFETY: Caller guarantees `view` is a live `NSView` (or null).
pub unsafe fn view_window(view: Id) -> Option<Id> {
    if view.is_null() {
        return None;
    }
    // SAFETY: `window` returns a `+0` window or `nil`.
    let window: Id = unsafe { send0(view, window()) };
    (!window.is_null()).then_some(window)
}

/// Returns whether `view` is hidden or has a hidden ancestor.
///
/// # Safety
/// `view` must be a live `NSView`.
pub unsafe fn hidden_or_ancestor_hidden(view: Id) -> bool {
    if view.is_null() {
        return true;
    }
    // SAFETY: the selector is implemented by `NSView` for every live instance.
    let hidden: i8 = unsafe { send0(view, is_hidden_or_has_hidden_ancestor()) };
    hidden != NO
}

/// Hit-tests `point` (in `view`'s superview coordinates) against `view`, returning the deepest
/// hit view, or `None` when the point passes through.
///
/// # Safety
/// `view` must be a live `NSView` attached to a window.
pub unsafe fn hit_at(view: Id, point: CGPoint) -> Option<Id> {
    if view.is_null() {
        return None;
    }
    // SAFETY: `hitTest:` takes a point in the receiver's superview space and returns a `+0` view
    // or `nil`.
    let hit: Id = unsafe { send_point(view, hit_test(), point) };
    (!hit.is_null()).then_some(hit)
}

/// Converts `point` in `view`'s coordinate space to the window's base coordinates.
///
/// # Safety
/// `view` must be a live `NSView` attached to a window.
pub unsafe fn point_in_window(view: Id, point: CGPoint) -> CGPoint {
    // SAFETY: `convertPoint:toView:` takes the point in the receiver's space and a target view;
    // `nil` converts to the window's base coordinate space.
    let msg: unsafe extern "C-unwind" fn(Id, Sel, CGPoint, Id) -> CGPoint = unsafe {
        mem::transmute::<*const (), unsafe extern "C-unwind" fn(Id, Sel, CGPoint, Id) -> CGPoint>(
            objc_msgSend as *const (),
        )
    };
    if std::env::var_os("AUX_RUNE_TRACE").is_some() {
        eprintln!("      convert: view={view:p} point={point:?}");
    }
    // SAFETY: caller guaranteed both views are live in one window; `convertPoint:toView:` takes
    // the point in the receiver's space and the target view.
    let out = unsafe { msg(view, convert_point_to_view(), point, std::ptr::null_mut()) };
    if std::env::var_os("AUX_RUNE_TRACE").is_some() {
        eprintln!("      convert -> {out:?}");
    }
    out
}

/// Value of AppKit's `NSFontAttributeName` for attribute dictionaries.
///
/// The constant is documented as the literal `@"NSFont"`; building the string directly avoids a
/// `dlsym` read of a data symbol, which resolves to garbage in a plain executable on this OS.
fn font_attribute_name() -> Option<Id> {
    ns_string("NSFont")
}

/// Value of AppKit's `NSForegroundColorAttributeName` (`@"NSColor"`).
fn colour_attribute_name() -> Option<Id> {
    ns_string("NSColor")
}

/// One attribute dictionary for string drawing: font plus colour.
///
/// # Safety
/// `font` and `colour` must be live AppKit objects; the returned dictionary is autoreleased and
/// valid for the current call only.
#[must_use]
// SAFETY: Caller guarantees `font` and `colour` are live AppKit objects.
pub unsafe fn text_attributes(font: Id, colour: Id) -> Option<Id> {
    let dictionary_class = class("NSMutableDictionary")?;
    let (Some(font_key), Some(colour_key)) = (font_attribute_name(), colour_attribute_name())
    else {
        return None;
    };
    // SAFETY: `dictionary` returns an autoreleased empty mutable dictionary; each key is AppKit's
    // own process-lifetime name and the values are retained by the dictionary.
    unsafe {
        let dictionary: Id = send0(dictionary_class, mutable_dictionary());
        if dictionary.is_null() {
            return None;
        }
        let _: () = send_two(dictionary, set_object_for_key(), font, font_key);
        let _: () = send_two(dictionary, set_object_for_key(), colour, colour_key);
        Some(dictionary)
    }
}

/// Sends a selector taking two object arguments.
///
/// # Safety
/// As [`send0`]; both arguments must match the selector's ABI.
// SAFETY: Caller guarantees `obj` is live, responds to `sel`, and `A`, `B`, `R` match the selector's ABI.
pub unsafe fn send_two<R, A, B>(obj: Id, sel: Sel, a: A, b: B) -> R {
    // SAFETY: caller guarantees the object, selector and argument ABI.
    let msg: unsafe extern "C-unwind" fn(Id, Sel, A, B) -> R = unsafe {
        mem::transmute::<*const (), unsafe extern "C-unwind" fn(Id, Sel, A, B) -> R>(
            objc_msgSend as *const (),
        )
    };
    // SAFETY: caller upheld the object, selector and argument contract.
    unsafe { msg(obj, sel, a, b) }
}

/// Draws `text` at `point` with `attributes`.
///
/// The receiver is the string, not the view: `NSString` draws into the current context itself.
///
/// # Safety
/// `text` and `attributes` must be live AppKit objects and a graphics context must be current
/// (inside `drawRect:`).
pub unsafe fn draw_text(text: Id, point: CGPoint, attributes: Id) {
    // SAFETY: caller guarantees liveness and a current context. The point is passed as two
    // `f64`s, which is how arm64 passes a `CGPoint` HFA.
    unsafe {
        let msg: unsafe extern "C-unwind" fn(Id, Sel, f64, f64, Id) =
            mem::transmute::<*const (), unsafe extern "C-unwind" fn(Id, Sel, f64, f64, Id)>(
                objc_msgSend as *const (),
            );
        let _: () = msg(text, draw_at_point(), point.x, point.y, attributes);
    }
}

/// Builds an autoreleased `NSString` from `text`, or `None` when it has an interior NUL.
#[must_use]
pub fn ns_string(text: &str) -> Option<Id> {
    let c_text = std::ffi::CString::new(text).ok()?;
    let class = class("NSString")?;
    // SAFETY: `class` is the live `NSString` class and `c_text` is NUL-terminated for the call.
    let string: Id = unsafe { send1(class, string_with_utf8(), c_text.as_ptr()) };
    (!string.is_null()).then_some(string)
}

/// A system font of `size` points, bold when `bold`.
#[must_use]
pub fn font_of_size(size: f64, bold: bool) -> Option<Id> {
    let class = class("NSFont")?;
    let selector = if bold {
        bold_system_font()
    } else {
        system_font()
    };
    // SAFETY: `class` is the live `NSFont` class and the selector takes one `CGFloat`.
    let font: Id = unsafe { send1(class, selector, size) };
    (!font.is_null()).then_some(font)
}

/// A monospaced system font of `size` points.
#[must_use]
pub fn monospaced_font(size: f64) -> Option<Id> {
    let class = class("NSFont")?;
    // SAFETY: `monospacedSystemFontOfSize:weight:` takes a `CGFloat` and a `CGFloat` weight.
    let font: Id = unsafe { send_two(class, system_monospaced_font(), size, 0.5_f64) };
    (!font.is_null()).then_some(font)
}

/// One AppKit shared colour, or `None` when it is not linked.
#[must_use]
pub fn colour(name: &str) -> Option<Id> {
    let class = class("NSColor")?;
    let selector = match name {
        "white" => white_color(),
        "red" => system_red_color(),
        "green" => system_green_color(),
        "secondary" => secondary_label_color(),
        _ => secondary_label_color(),
    };
    // SAFETY: `class` is the live `NSColor` class and each selector returns a shared colour.
    let value: Id = unsafe { send0(class, selector) };
    (!value.is_null()).then_some(value)
}

/// Sets the current fill colour to `colour`.
///
/// # Safety
/// `colour` must be a live `NSColor` and a graphics context must be current.
pub unsafe fn set_fill_colour(colour: Id) {
    // SAFETY: caller guarantees both; `setFill` takes no arguments.
    unsafe {
        let _: () = send0(colour, set_fill());
    }
}

/// Builds an autoreleased calibrated colour.
#[must_use]
pub fn rgb_colour(red: f64, green: f64, blue: f64) -> Option<Id> {
    let class = class("NSColor")?;
    // SAFETY: `class` is the live `NSColor` class; the initializer takes four `CGFloat`s, which
    // arm64 passes in four vector registers.
    let colour: Id = unsafe {
        let msg: unsafe extern "C-unwind" fn(Id, Sel, f64, f64, f64, f64) -> Id =
            mem::transmute::<
                *const (),
                unsafe extern "C-unwind" fn(Id, Sel, f64, f64, f64, f64) -> Id,
            >(objc_msgSend as *const ());
        msg(class, calibrated_rgb(), red, green, blue, 1.0)
    };
    (!colour.is_null()).then_some(colour)
}

// SAFETY: Objective-C runtime, CoreGraphics, AppKit, and libc C ABI declarations; callers validate pointers, sizes, and ownership.
unsafe extern "C" {
    fn class_getInstanceVariable(class: Id, name: *const i8) -> *mut std::ffi::c_void;
    fn object_getIvar(obj: Id, ivar: *mut std::ffi::c_void) -> Id;
    fn object_setIvar(obj: Id, ivar: *mut std::ffi::c_void, value: Id);
    fn NSAccessibilityPostNotification(element: Id, notification: Id);
    fn dlsym(handle: *mut std::ffi::c_void, symbol: *const i8) -> *mut std::ffi::c_void;
    fn CGColorSpaceCreateDeviceRGB() -> *mut std::ffi::c_void;
    fn CGColorSpaceRelease(space: *mut std::ffi::c_void);
    fn CGDataProviderCreateWithData(
        info: *mut std::ffi::c_void,
        data: *const std::ffi::c_void,
        size: usize,
        // SAFETY: CoreGraphics release callback signature matching `CGDataProviderReleaseDataCallback`.
        release: Option<
            unsafe extern "C-unwind" fn(*mut std::ffi::c_void, *const std::ffi::c_void, usize),
        >,
    ) -> *mut std::ffi::c_void;
    fn CGDataProviderRelease(provider: *mut std::ffi::c_void);
    fn CGImageCreate(
        width: usize,
        height: usize,
        bits_per_component: usize,
        bits_per_pixel: usize,
        bytes_per_row: usize,
        space: *mut std::ffi::c_void,
        bitmap_info: u32,
        provider: *mut std::ffi::c_void,
        decode: *const f64,
        should_interpolate: i8,
        intent: i32,
    ) -> *mut std::ffi::c_void;
    fn CGImageRelease(image: *mut std::ffi::c_void);
    fn CGContextDrawImage(
        context: *mut std::ffi::c_void,
        rect: CGRect,
        image: *mut std::ffi::c_void,
    );
    fn malloc(size: usize) -> *mut std::ffi::c_void;
    fn free(pointer: *mut std::ffi::c_void);
}

/// One RGBA8 image built from a frame's pixels.
///
/// The provider owns a `malloc`ed copy, so the caller may drop the source buffer immediately.
pub struct Image(*mut std::ffi::c_void);

impl Image {
    /// Wraps `bytes` (`width`×`height`, tightly packed RGBA8, premultiplied alpha).
    ///
    /// Returns `None` when the extent is empty or CoreGraphics refuses the descriptors.
    #[must_use]
    pub fn new(bytes: &[u8], width: usize, height: usize) -> Option<Self> {
        if width == 0 || height == 0 {
            return None;
        }
        let length = width * height * 4;
        if bytes.len() < length {
            return None;
        }
        // SAFETY: every allocation below is checked before use; the provider holds the copy and
        // frees it through `free`, matching `malloc`.
        unsafe {
            let data = malloc(length);
            if data.is_null() {
                return None;
            }
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), data.cast::<u8>(), length);
            let provider = CGDataProviderCreateWithData(
                std::ptr::null_mut(),
                data.cast(),
                length,
                Some(release_buffer),
            );
            if provider.is_null() {
                free(data);
                return None;
            }
            let space = CGColorSpaceCreateDeviceRGB();
            if space.is_null() {
                CGDataProviderRelease(provider);
                return None;
            }
            // 8 bits per channel, 32 bits per pixel, byte order 32-big + premultiplied last.
            let image = CGImageCreate(
                width,
                height,
                8,
                32,
                width * 4,
                space,
                (2 << 12) | 2,
                provider,
                std::ptr::null(),
                0,
                0,
            );
            CGColorSpaceRelease(space);
            CGDataProviderRelease(provider);
            if image.is_null() {
                return None;
            }
            Some(Self(image))
        }
    }
}

/// Provider release callback: frees the copied buffer.
// SAFETY: Invoked exclusively by CoreGraphics with the `malloc`ed buffer created in `Image::new`.
unsafe extern "C-unwind" fn release_buffer(
    _info: *mut std::ffi::c_void,
    data: *const std::ffi::c_void,
    _size: usize,
) {
    // SAFETY: `data` came from `malloc` in `Image::new`.
    unsafe { free(data.cast_mut()) };
}

impl Drop for Image {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` is a `+1` `CGImage` created in `Image::new`.
            unsafe { CGImageRelease(self.0) };
            self.0 = std::ptr::null_mut();
        }
    }
}

/// Draws `image` into `rect` in the current context.
pub fn draw_image(image: &Image, rect: CGRect) {
    // SAFETY: the current context is AppKit's inside `drawRect:` and the image is alive.
    unsafe {
        let context_class = class("NSGraphicsContext");
        let Some(context_class) = context_class else {
            return;
        };
        let context: Id = send0(context_class, current_context());
        if context.is_null() {
            return;
        }
        let cg: Id = send0(context, cg_context());
        if cg.is_null() {
            return;
        }
        CGContextDrawImage(cg, rect, image.0);
    }
}

/// Posts an accessibility change for `element`.
///
/// # Safety
/// `element` must be a live accessibility element and `notification` a notification name.
// SAFETY: Caller guarantees `element` is a live accessibility element and `notification` is a valid notification name.
pub unsafe fn post_a11y(element: Id, notification: Id) {
    // SAFETY: caller guarantees both; the function only reads them.
    unsafe { NSAccessibilityPostNotification(element, notification) };
}

/// AppKit's `NSAccessibilityChildrenChangedNotification` name.
///
/// Resolved through the exported symbol and validated; the literal value (`AXChildrenChanged`) is
/// the fallback when the symbol is unavailable.
#[must_use]
pub fn children_changed_notification() -> Option<Id> {
    // SAFETY: `RTLD_DEFAULT` searches every loaded image and the symbol, when present, holds an
    // `NSString *` for the process lifetime.
    let resolved = unsafe {
        let symbol = c"NSAccessibilityChildrenChangedNotification";
        let address = dlsym((-2_isize) as *mut std::ffi::c_void, symbol.as_ptr());
        if address.is_null() {
            None
        } else {
            let value = std::ptr::read_unaligned(address.cast::<Id>());
            (!value.is_null()).then_some(value)
        }
    };
    resolved.or_else(|| ns_string("AXChildrenChanged"))
}

/// Instance variable `name` of `class`, resolved once per call.
///
/// # Safety
/// `class` must be a live class that declares the variable.
#[must_use]
// SAFETY: Caller guarantees `class` is a live Objective-C class.
pub unsafe fn ivar(class: Id, name: &str) -> Option<*mut std::ffi::c_void> {
    let name = c_string(name);
    // SAFETY: caller guarantees the class; the name is NUL-terminated for the call.
    let ivar = unsafe { class_getInstanceVariable(class, name.as_ptr()) };
    (!ivar.is_null()).then_some(ivar)
}

/// Reads a pointer-sized instance variable.
///
/// # Safety
/// `obj` must be live and `ivar` must belong to its class.
#[must_use]
pub unsafe fn get_ivar(obj: Id, ivar: *mut std::ffi::c_void) -> usize {
    // SAFETY: caller guarantees both; the variable is declared pointer-sized.
    unsafe { object_getIvar(obj, ivar) as usize }
}

/// Writes a pointer-sized instance variable.
///
/// # Safety
/// `obj` must be live and `ivar` must belong to its class.
pub unsafe fn set_ivar(obj: Id, ivar: *mut std::ffi::c_void, value: usize) {
    // SAFETY: caller guarantees both; the variable is declared pointer-sized.
    unsafe { object_setIvar(obj, ivar, value as Id) };
}

/// Builds an autoreleased array holding `objects`, or `nil` for an empty slice.
#[must_use]
pub fn id_array(objects: &[Id]) -> Id {
    if objects.is_empty() {
        return std::ptr::null_mut();
    }
    let Some(class) = class("NSArray") else {
        return std::ptr::null_mut();
    };
    // SAFETY: the array factory copies the pointers; `objects` is valid for the call.
    unsafe {
        let msg: unsafe extern "C" fn(Id, Sel, *const Id, usize) -> Id =
            mem::transmute::<*const (), unsafe extern "C" fn(Id, Sel, *const Id, usize) -> Id>(
                objc_msgSend as *const (),
            );
        msg(class, array_with_objects(), objects.as_ptr(), objects.len())
    }
}

/// Installs `value` as an accessibility attribute override on `element`.
///
/// # Safety
/// `element` must be live and `value` a valid value for `attribute` (`@"AXChildren"` here).
// SAFETY: Caller guarantees `element` is live and `value` is valid for `attribute`.
pub unsafe fn set_a11y_override(element: Id, value: Id, attribute: Id) {
    // SAFETY: caller guarantees the objects; the selector copies what it needs.
    unsafe {
        let _: i8 = send_two(element, accessibility_set_override(), value, attribute);
    }
}

/// `NSRange` as AppKit passes it: location then length, both `NSUInteger`.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NSRange {
    /// First index.
    pub location: usize,
    /// Count from `location`.
    pub length: usize,
}

/// `NSNotFound` for an absent range.
pub const NOT_FOUND: usize = usize::MAX;

/// Sends a `NSTextInputClient` selection message: text plus two ranges.
///
/// # Safety
/// `obj` must be live and implement the selector; both ranges are value types.
// SAFETY: Caller guarantees `obj` is live and implements `sel` with `(Id, NSRange, NSRange)`.
pub unsafe fn send_text_ranges(obj: Id, sel: Sel, text: Id, first: NSRange, second: NSRange) {
    // SAFETY: caller guarantees the receiver and selector; the aggregates are register-passed.
    unsafe {
        let msg: unsafe extern "C-unwind" fn(Id, Sel, Id, NSRange, NSRange) = mem::transmute::<
            *const (),
            unsafe extern "C-unwind" fn(Id, Sel, Id, NSRange, NSRange),
        >(
            objc_msgSend as *const (),
        );
        let _: () = msg(obj, sel, text, first, second);
    }
}

/// Reads an `NSString` passed by AppKit.
///
/// # Safety
/// `text` must be a live `NSString` or null.
#[must_use]
// SAFETY: Caller guarantees `text` is a live `NSString` or null.
pub unsafe fn string_value(text: Id) -> Option<String> {
    if text.is_null() {
        return None;
    }
    // SAFETY: caller guarantees liveness; `UTF8String` returns a NUL-terminated buffer owned by
    // the string for the duration of the call.
    let bytes: *const i8 = unsafe { send0(text, utf8_string()) };
    if bytes.is_null() {
        return None;
    }
    // SAFETY: the buffer is NUL-terminated and owned by the live string.
    Some(
        unsafe { std::ffi::CStr::from_ptr(bytes) }
            .to_string_lossy()
            .into_owned(),
    )
}

/// Name of a selector, for `doCommandBySelector:`.
#[must_use]
pub fn class_name_of_selector(selector: Sel) -> String {
    if selector.is_null() {
        return String::new();
    }
    // SAFETY: any registered selector is a NUL-terminated C string owned by the runtime.
    unsafe { std::ffi::CStr::from_ptr(selector.cast::<i8>()) }
        .to_string_lossy()
        .into_owned()
}

/// Converts a rect from `view` space to its window's base space.
///
/// # Safety
/// `view` must be a live view in a window.
#[must_use]
pub unsafe fn convert_rect_to_window(view: Id, rect: CGRect) -> CGRect {
    // SAFETY: caller guarantees liveness; `convertRect:toView:` with a null target converts to
    // window coordinates.
    unsafe {
        let msg: unsafe extern "C-unwind" fn(Id, Sel, CGRect, Id) -> CGRect = mem::transmute::<
            *const (),
            unsafe extern "C-unwind" fn(Id, Sel, CGRect, Id) -> CGRect,
        >(
            objc_msgSend as *const (),
        );
        msg(view, convert_rect_to_view(), rect, std::ptr::null_mut())
    }
}

/// Converts a rect from window base space to screen space.
///
/// # Safety
/// `window` must be live.
#[must_use]
// SAFETY: Caller guarantees `window` is a live `NSWindow`.
pub unsafe fn convert_rect_to_screen(window: Id, rect: CGRect) -> CGRect {
    // SAFETY: caller guarantees liveness; `convertRectToScreen:` takes one rect.
    unsafe {
        let msg: unsafe extern "C-unwind" fn(Id, Sel, CGRect) -> CGRect =
            mem::transmute::<*const (), unsafe extern "C-unwind" fn(Id, Sel, CGRect) -> CGRect>(
                objc_msgSend as *const (),
            );
        msg(window, convert_rect_to_screen_sel(), rect)
    }
}
