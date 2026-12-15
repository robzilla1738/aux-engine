//! Exact arm64 Objective-C runtime, `AppKit`, CoreFoundation, and CoreGraphics
//! FFI declarations for the native window (display and input v2).
//!
//! Every `objc_msgSend` prototype below is monomorphic and non-variadic. The
//! signatures match the arm64 Darwin ABI for the specific selectors used by
//! the safe platform wrapper. No variadic Objective-C call is made.
//!
//! Spec: Apple Objective-C Runtime ABI (arm64); `AppKit` headers (`NSWindow`,
//! `NSApplication`, `NSView`); CoreGraphics headers (`CGImageCreate`).

#![allow(unsafe_code)]
#![allow(clippy::missing_safety_doc)]
// `objc_msgSend` is one untyped runtime symbol. Rust correctly warns that the
// monomorphic ABI-specialized declarations below have different Rust signatures;
// this is intentional and is the only standards-compliant way to make exact
// non-variadic arm64 Objective-C calls without a wrapper crate.
#![allow(clashing_extern_declarations)]

use std::ffi::{CStr, c_char, c_void};

pub(crate) type Id = *mut c_void;
pub(crate) type Sel = *mut c_void;

/// `NSRect`: two `f64` points by value, exactly as `AppKit` passes it.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct NsRect {
    pub(crate) x: f64,
    pub(crate) y: f64,
    pub(crate) width: f64,
    pub(crate) height: f64,
}

/// `NSPoint`: two `f64` coordinates by value, exactly as `AppKit` passes it.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct NsPoint {
    pub(crate) x: f64,
    pub(crate) y: f64,
}

// SAFETY: These symbols are stable exports of the Apple Objective-C runtime on
// macOS arm64. The `objc_msgSend` prototypes are exact, non-variadic signatures
// for only the message shapes invoked in this module; passing the declared
// argument types through these symbols is ABI-correct.
#[link(name = "objc")]
#[allow(unsafe_code)]
unsafe extern "C" {
    pub(crate) fn objc_getClass(name: *const c_char) -> Id;
    pub(crate) fn sel_registerName(name: *const c_char) -> Sel;
    #[link_name = "objc_msgSend"]
    fn msg_id0(receiver: Id, selector: Sel) -> Id;
    #[link_name = "objc_msgSend"]
    fn msg_id2_ptr_usize_usize(
        receiver: Id,
        selector: Sel,
        ptr: *const c_void,
        len: usize,
        encoding: usize,
    ) -> Id;
    #[link_name = "objc_msgSend"]
    fn msg_id_init_window(
        receiver: Id,
        selector: Sel,
        content_rect: NsRect,
        style_mask: u64,
        backing: i64,
        defer: u8,
    ) -> Id;
    #[link_name = "objc_msgSend"]
    fn msg_id1_f64(receiver: Id, selector: Sel, arg0: f64) -> Id;
    #[link_name = "objc_msgSend"]
    fn msg_id_next_event(
        receiver: Id,
        selector: Sel,
        mask: u64,
        until_date: Id,
        mode: Id,
        dequeue: u8,
    ) -> Id;
    #[link_name = "objc_msgSend"]
    fn msg_void0(receiver: Id, selector: Sel);
    #[link_name = "objc_msgSend"]
    fn msg_void1_id(receiver: Id, selector: Sel, arg0: Id);
    #[link_name = "objc_msgSend"]
    fn msg_void1_usize(receiver: Id, selector: Sel, arg0: usize);
    #[link_name = "objc_msgSend"]
    fn msg_void1_bool(receiver: Id, selector: Sel, arg0: u8);
    #[link_name = "objc_msgSend"]
    fn msg_bool0(receiver: Id, selector: Sel) -> u8;
    #[link_name = "objc_msgSend"]
    fn msg_rect0(receiver: Id, selector: Sel) -> NsRect;
    #[link_name = "objc_msgSend"]
    fn msg_usize0(receiver: Id, selector: Sel) -> usize;
    #[link_name = "objc_msgSend"]
    fn msg_point0(receiver: Id, selector: Sel) -> NsPoint;
    #[link_name = "objc_msgSend"]
    fn msg_f64_0(receiver: Id, selector: Sel) -> f64;
    #[link_name = "objc_msgSend"]
    fn msg_u16_1_usize(receiver: Id, selector: Sel, arg0: usize) -> u16;
}

// SAFETY: `NSApp` is a stable exported AppKit global holding the shared
// `NSApplication` instance (null until `sharedApplication` runs). Reading it
// anchors the AppKit framework load so `NSWindow`/`NSApplication` class
// lookups resolve in processes that reference no other AppKit symbol.
#[link(name = "AppKit", kind = "framework")]
#[allow(unsafe_code)]
unsafe extern "C" {
    pub(crate) static NSApp: Id;
}

// SAFETY: `NSDefaultRunLoopMode` is a stable exported Foundation global
// holding the default run-loop mode string used by
// `nextEventMatchingMask:untilDate:inMode:dequeue:`.
#[link(name = "Foundation", kind = "framework")]
#[allow(unsafe_code)]
unsafe extern "C" {
    pub(crate) static NSDefaultRunLoopMode: Id;
}

// SAFETY: `CFDataCreate` copies the caller's bytes into a new immutable
// `CFData` (+1) or returns null; `CFRelease` releases one owning reference
// to any CoreFoundation type (CFData, CGImage, CGDataProvider, and
// CGColorSpace are all toll-free CF types). Both are stable CoreFoundation
// exports and the argument types below match their headers exactly.
#[link(name = "CoreFoundation", kind = "framework")]
#[allow(unsafe_code)]
unsafe extern "C" {
    #[link_name = "CFDataCreate"]
    fn cf_data_create_symbol(
        allocator: *const c_void,
        bytes: *const u8,
        length: usize,
    ) -> *mut c_void;
    #[link_name = "CFRelease"]
    fn cf_release_symbol(object: *const c_void);
}

// SAFETY: These are stable CoreGraphics exports. `CGImageCreate` retains its
// color space and data provider and copies no pixel bytes itself, so callers
// hand it a provider backed by a copied `CFData` (see the platform module).
// `CGDataProviderCreateWithCFData` retains the `CFData` it is given. Null
// decode/shouldInterpolate/intent arguments match the documented defaults.
#[link(name = "CoreGraphics", kind = "framework")]
#[allow(unsafe_code)]
unsafe extern "C" {
    #[link_name = "CGColorSpaceCreateDeviceRGB"]
    fn cg_color_space_create_device_rgb_symbol() -> *mut c_void;
    #[link_name = "CGDataProviderCreateWithCFData"]
    fn cg_data_provider_create_with_cf_data_symbol(data: *const c_void) -> *mut c_void;
    #[link_name = "CGImageCreate"]
    #[allow(clippy::too_many_arguments)]
    fn cg_image_create_symbol(
        width: usize,
        height: usize,
        bits_per_component: usize,
        bits_per_pixel: usize,
        bytes_per_row: usize,
        color_space: *const c_void,
        bitmap_info: u32,
        provider: *const c_void,
        decode: *const f64,
        should_interpolate: u8,
        intent: i32,
    ) -> *mut c_void;
}

pub(crate) fn class(name: &CStr) -> Option<Id> {
    // SAFETY: `name` is a valid NUL-terminated `CStr`, and `objc_getClass` does
    // not retain or mutate it. The returned object pointer is checked for null
    // by the caller before use.
    #[allow(unsafe_code)]
    let cls = unsafe { objc_getClass(name.as_ptr()) };
    (!cls.is_null()).then_some(cls)
}

pub(crate) fn selector(name: &CStr) -> Option<Sel> {
    // SAFETY: `name` is a valid NUL-terminated `CStr`, and `sel_registerName`
    // only reads it. The returned selector is immutable and owned by the runtime.
    #[allow(unsafe_code)]
    let sel = unsafe { sel_registerName(name.as_ptr()) };
    (!sel.is_null()).then_some(sel)
}

pub(crate) fn ns_app_global() -> Id {
    // SAFETY: `NSApp` is an exported AppKit global variable of object-pointer
    // type; reading it only copies the current shared-application pointer,
    // which the caller treats as borrowed and never releases.
    #[allow(unsafe_code)]
    unsafe {
        NSApp
    }
}

pub(crate) fn ns_default_run_loop_mode() -> Id {
    // SAFETY: `NSDefaultRunLoopMode` is an exported Foundation global of
    // object-pointer type; reading it copies the borrowed mode string,
    // which the caller passes to AppKit and never releases.
    #[allow(unsafe_code)]
    unsafe {
        NSDefaultRunLoopMode
    }
}

pub(crate) fn send_id0(receiver: Id, selector: Sel) -> Id {
    // SAFETY: All module call sites pass a live Objective-C object or class as
    // `receiver`, a selector whose native signature has zero arguments and an
    // object return, and use the result only for the documented object type.
    #[allow(unsafe_code)]
    unsafe {
        msg_id0(receiver, selector)
    }
}

pub(crate) fn send_id2_ptr_usize_usize(
    receiver: Id,
    selector: Sel,
    ptr: *const c_void,
    len: usize,
    encoding: usize,
) -> Id {
    // SAFETY: The only use is `NSString initWithBytes:length:encoding:`. Callers
    // guarantee `ptr` is readable for exactly `len` bytes, and `encoding` is the
    // documented `NSUTF8StringEncoding` value.
    #[allow(unsafe_code)]
    unsafe {
        msg_id2_ptr_usize_usize(receiver, selector, ptr, len, encoding)
    }
}

pub(crate) fn send_id_init_window(
    receiver: Id,
    selector: Sel,
    content_rect: NsRect,
    style_mask: u64,
    backing: i64,
    defer: u8,
) -> Id {
    // SAFETY: The only use is `NSWindow initWithContentRect:styleMask:backing:defer:`
    // on a freshly allocated window. `NsRect` is `#[repr(C)]` and passed by
    // value exactly as the arm64 Darwin ABI requires; the remaining arguments
    // match the documented enum/scalar types.
    #[allow(unsafe_code)]
    unsafe {
        msg_id_init_window(receiver, selector, content_rect, style_mask, backing, defer)
    }
}

pub(crate) fn send_id1_f64(receiver: Id, selector: Sel, arg: f64) -> Id {
    // SAFETY: The only use is `NSDate dateWithTimeIntervalSinceNow:` on the
    // `NSDate` class object; the sole argument is an `NSTimeInterval` (`f64`)
    // and the return is an autoreleased `NSDate`.
    #[allow(unsafe_code)]
    unsafe {
        msg_id1_f64(receiver, selector, arg)
    }
}

pub(crate) fn send_id_next_event(
    receiver: Id,
    selector: Sel,
    mask: u64,
    until_date: Id,
    mode: Id,
    dequeue: bool,
) -> Id {
    // SAFETY: The only use is
    // `NSApplication nextEventMatchingMask:untilDate:inMode:dequeue:` (the
    // three-argument convenience selector does not exist in the modern SDK
    // and raises `doesNotRecognizeSelector`). `mask` is an `NSEventMask`,
    // `until_date` is a live autoreleased `NSDate` created for this call,
    // `mode` is the exported `NSDefaultRunLoopMode` string, and `dequeue`
    // is a Darwin `BOOL`.
    #[allow(unsafe_code)]
    unsafe {
        msg_id_next_event(
            receiver,
            selector,
            mask,
            until_date,
            mode,
            u8::from(dequeue),
        )
    }
}

pub(crate) fn send_void0(receiver: Id, selector: Sel) {
    // SAFETY: All module call sites pass a live object and a selector with zero
    // arguments and void return, then obey that object's lifetime rules.
    #[allow(unsafe_code)]
    unsafe {
        msg_void0(receiver, selector);
    }
}

pub(crate) fn send_void1_ptr(receiver: Id, selector: Sel, arg: *mut c_void) {
    // SAFETY: All module call sites pass a live object, a matching selector,
    // and a valid pointer argument (`Id`, null, or `Sel`) matching the
    // documented AppKit method signature on arm64 Darwin.
    #[allow(unsafe_code)]
    unsafe {
        msg_void1_id(receiver, selector, arg);
    }
}

pub(crate) fn send_void1_id(receiver: Id, selector: Sel, arg: Id) {
    send_void1_ptr(receiver, selector, arg);
}

pub(crate) fn send_void1_sel(receiver: Id, selector: Sel, arg: Sel) {
    send_void1_ptr(receiver, selector, arg);
}

pub(crate) fn send_void1_usize(receiver: Id, selector: Sel, arg: usize) {
    // SAFETY: The only use is `NSApplication setActivationPolicy:` on the
    // shared application; the sole argument is an `NSUInteger`-backed enum.
    #[allow(unsafe_code)]
    unsafe {
        msg_void1_usize(receiver, selector, arg);
    }
}

pub(crate) fn send_void1_bool(receiver: Id, selector: Sel, arg: bool) {
    // SAFETY: All module call sites pass a live object and a selector whose
    // sole argument is Objective-C `BOOL` (`u8` on arm64 Darwin) and whose
    // return type is void.
    #[allow(unsafe_code)]
    unsafe {
        msg_void1_bool(receiver, selector, u8::from(arg));
    }
}

pub(crate) fn send_bool0(receiver: Id, selector: Sel) -> bool {
    // SAFETY: All module call sites pass a live object or class and a
    // zero-argument selector returning `BOOL` (`u8` on arm64 Darwin), such as
    // `NSThread isMainThread` and `NSWindow isVisible`.
    #[allow(unsafe_code)]
    unsafe {
        msg_bool0(receiver, selector) != 0
    }
}

pub(crate) fn send_rect0(receiver: Id, selector: Sel) -> NsRect {
    // SAFETY: The only use is `NSWindow frame` on a live window. `NsRect` is
    // `#[repr(C)]` and returned by value exactly as the arm64 Darwin ABI
    // requires for this selector.
    #[allow(unsafe_code)]
    unsafe {
        msg_rect0(receiver, selector)
    }
}

pub(crate) fn send_usize0(receiver: Id, selector: Sel) -> usize {
    // SAFETY: Call sites pass a live object and a zero-argument selector
    // returning `NSUInteger`/`NSInteger` (`usize` on arm64 Darwin): `NSEvent
    // type`/`modifierFlags`/`clickCount`, `NSString length`, and `NSWindow
    // windowNumber`. The return is a plain integer, never a pointer.
    #[allow(unsafe_code)]
    unsafe {
        msg_usize0(receiver, selector)
    }
}

pub(crate) fn send_point0(receiver: Id, selector: Sel) -> NsPoint {
    // SAFETY: The only use is `NSEvent locationInWindow` on a live,
    // dequeued event. `NsPoint` is `#[repr(C)]` and returned by value
    // exactly as the arm64 Darwin ABI requires for this selector.
    #[allow(unsafe_code)]
    unsafe {
        msg_point0(receiver, selector)
    }
}

pub(crate) fn send_f64_0(receiver: Id, selector: Sel) -> f64 {
    // SAFETY: Call sites pass a live object and a zero-argument selector
    // returning `CGFloat` (`f64` on arm64 Darwin): `NSWindow
    // backingScaleFactor` and `NSEvent scrollingDeltaX`/`scrollingDeltaY`.
    #[allow(unsafe_code)]
    unsafe {
        msg_f64_0(receiver, selector)
    }
}

pub(crate) fn send_u16_1_usize(receiver: Id, selector: Sel, index: usize) -> u16 {
    // SAFETY: The only use is `NSString characterAtIndex:` on a live string
    // whose `length` the caller read first; `index` is always below that
    // length, and the return is one UTF-16 code unit (`unichar`).
    #[allow(unsafe_code)]
    unsafe {
        msg_u16_1_usize(receiver, selector, index)
    }
}

pub(crate) fn cf_data_create(bytes: &[u8]) -> *mut c_void {
    // SAFETY: `bytes` is a live slice readable for exactly its length during
    // this synchronous call, and `CFDataCreate` copies the bytes into a new
    // `CFData` (+1) owned by the caller. A null allocator selects the default.
    #[allow(unsafe_code)]
    unsafe {
        cf_data_create_symbol(std::ptr::null(), bytes.as_ptr(), bytes.len())
    }
}

pub(crate) fn cg_data_provider_create_with_cf_data(data: *const c_void) -> *mut c_void {
    // SAFETY: `data` is a live `CFData` owned by the caller for the duration
    // of this call; the provider retains it and returns a new provider (+1)
    // or null.
    #[allow(unsafe_code)]
    unsafe {
        cg_data_provider_create_with_cf_data_symbol(data)
    }
}

pub(crate) fn cg_color_space_create_device_rgb() -> *mut c_void {
    // SAFETY: `CGColorSpaceCreateDeviceRGB` takes no inputs and returns a new
    // RGB color space (+1) owned by the caller, or null on failure.
    #[allow(unsafe_code)]
    unsafe {
        cg_color_space_create_device_rgb_symbol()
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn cg_image_create(
    width: usize,
    height: usize,
    bytes_per_row: usize,
    color_space: *const c_void,
    bitmap_info: u32,
    provider: *const c_void,
) -> *mut c_void {
    // SAFETY: Callers pass a validated tightly packed RGBA8 buffer geometry, a
    // live device-RGB color space, a live provider over a copied `CFData`, and
    // the documented `kCGBitmapByteOrder32Big | kCGImageAlphaLastNonPremult`
    // flags for straight (non-premultiplied) RGBA bytes. Null decode array and
    // rendering intent 0 are the documented defaults; the result is a new
    // `CGImage` (+1) owned by the caller, or null.
    #[allow(unsafe_code)]
    unsafe {
        cg_image_create_symbol(
            width,
            height,
            8,
            32,
            bytes_per_row,
            color_space,
            bitmap_info,
            provider,
            std::ptr::null(),
            0,
            0,
        )
    }
}

pub(crate) fn cf_release(object: *const c_void) {
    // SAFETY: Every call site passes a non-null CoreFoundation object whose one
    // owning reference this module holds (from `CFDataCreate`, a CG create
    // function, or an `alloc`/`init` retained object being balanced exactly
    // once on drop). Releasing balances that single reference.
    #[allow(unsafe_code)]
    unsafe {
        cf_release_symbol(object);
    }
}

pub(crate) fn release_object(object: Id) {
    if object.is_null() {
        return;
    }
    if let Some(sel) = selector(c"release") {
        send_void0(object, sel);
    }
}
