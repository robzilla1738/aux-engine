//! Exact non-variadic arm64 Objective-C runtime and Metal FFI declarations.
//!
//! Every `objc_msgSend` prototype below is monomorphic and non-variadic. The
//! signatures match the arm64 Darwin ABI for the specific selectors used by the
//! safe Metal backend wrapper. No variadic Objective-C call is made.
//!
//! Spec: Apple Objective-C Runtime ABI (arm64); Apple Metal Framework headers.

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

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct MtlSize {
    pub(crate) width: usize,
    pub(crate) height: usize,
    pub(crate) depth: usize,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct MtlOrigin {
    pub(crate) x: usize,
    pub(crate) y: usize,
    pub(crate) z: usize,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct MtlRegion {
    pub(crate) origin: MtlOrigin,
    pub(crate) size: MtlSize,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct MtlClearColor {
    pub(crate) red: f64,
    pub(crate) green: f64,
    pub(crate) blue: f64,
    pub(crate) alpha: f64,
}

// SAFETY: These symbols are stable exports of the Apple Objective-C runtime and
// Metal framework on macOS arm64. The `objc_msgSend` prototypes are exact,
// non-variadic signatures for only the message shapes invoked in this module;
// passing the declared argument types through these symbols is ABI-correct.
#[link(name = "objc")]
#[allow(unsafe_code)]
unsafe extern "C" {
    pub(crate) fn objc_getClass(name: *const c_char) -> Id;
    pub(crate) fn sel_registerName(name: *const c_char) -> Sel;
    #[link_name = "objc_msgSend"]
    fn msg_id0(receiver: Id, selector: Sel) -> Id;
    #[link_name = "objc_msgSend"]
    fn msg_id1_id(receiver: Id, selector: Sel, arg0: Id) -> Id;
    #[link_name = "objc_msgSend"]
    fn msg_id1_usize(receiver: Id, selector: Sel, arg0: usize) -> Id;
    #[link_name = "objc_msgSend"]
    fn msg_id2_ptr_usize_usize(
        receiver: Id,
        selector: Sel,
        arg0: *const c_void,
        arg1: usize,
        arg2: usize,
    ) -> Id;
    #[link_name = "objc_msgSend"]
    fn msg_id2_usize_usize(receiver: Id, selector: Sel, arg0: usize, arg1: usize) -> Id;
    #[link_name = "objc_msgSend"]
    fn msg_id3_id_id_err(receiver: Id, selector: Sel, arg0: Id, arg1: Id, error: *mut Id) -> Id;
    #[link_name = "objc_msgSend"]
    fn msg_id2_id_err(receiver: Id, selector: Sel, arg0: Id, error: *mut Id) -> Id;
    #[link_name = "objc_msgSend"]
    fn msg_id4_format_width_height_mipmapped(
        receiver: Id,
        selector: Sel,
        format: usize,
        width: usize,
        height: usize,
        mipmapped: u8,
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
    fn msg_void1_clear_color(receiver: Id, selector: Sel, color: MtlClearColor);
    #[link_name = "objc_msgSend"]
    fn msg_void3_id_usize_usize(receiver: Id, selector: Sel, arg0: Id, arg1: usize, arg2: usize);
    #[link_name = "objc_msgSend"]
    fn msg_void2_size_size(receiver: Id, selector: Sel, arg0: MtlSize, arg1: MtlSize);
    #[link_name = "objc_msgSend"]
    fn msg_void4_usize(
        receiver: Id,
        selector: Sel,
        arg0: usize,
        arg1: usize,
        arg2: usize,
        arg3: usize,
    );
    #[link_name = "objc_msgSend"]
    fn msg_void4_replace_region(
        receiver: Id,
        selector: Sel,
        region: MtlRegion,
        level: usize,
        bytes: *const c_void,
        bytes_per_row: usize,
    );
    #[link_name = "objc_msgSend"]
    fn msg_void4_get_bytes(
        receiver: Id,
        selector: Sel,
        bytes: *mut c_void,
        bytes_per_row: usize,
        region: MtlRegion,
        level: usize,
    );
    #[link_name = "objc_msgSend"]
    fn msg_usize0(receiver: Id, selector: Sel) -> usize;
    #[link_name = "objc_msgSend"]
    fn msg_cptr0(receiver: Id, selector: Sel) -> *const c_char;
    #[link_name = "objc_msgSend"]
    fn msg_mut_ptr0(receiver: Id, selector: Sel) -> *mut c_void;
    #[link_name = "objc_msgSend"]
    fn msg_id3_id_ptr_usize(
        receiver: Id,
        selector: Sel,
        arg0: Id,
        arg1: *mut c_void,
        arg2: usize,
    ) -> Id;
    #[link_name = "objc_msgSend"]
    fn msg_void2_id_u64(receiver: Id, selector: Sel, arg0: Id, arg1: u64);
    #[link_name = "objc_msgSend"]
    fn msg_void1_u64(receiver: Id, selector: Sel, arg0: u64);
    #[link_name = "objc_msgSend"]
    fn msg_u64_0(receiver: Id, selector: Sel) -> u64;
}

// SAFETY: `IOSurface` and `CoreFoundation` symbols and callback tables are
// stable macOS system framework exports matching the documented C ABI.
#[link(name = "IOSurface", kind = "framework")]
#[link(name = "CoreFoundation", kind = "framework")]
#[allow(unsafe_code, clippy::duplicated_attributes)]
unsafe extern "C" {
    static kCFTypeDictionaryKeyCallBacks: u8;
    static kCFTypeDictionaryValueCallBacks: u8;
    static kCFBooleanTrue: Id;
    fn CFStringCreateWithBytes(
        alloc: *const c_void,
        bytes: *const u8,
        num_bytes: isize,
        encoding: u32,
        is_external_representation: u8,
    ) -> Id;
    fn CFNumberCreate(alloc: *const c_void, the_type: isize, value_ptr: *const c_void) -> Id;
    fn CFDictionaryCreate(
        alloc: *const c_void,
        keys: *const Id,
        values: *const Id,
        num_values: isize,
        key_callbacks: *const u8,
        value_callbacks: *const u8,
    ) -> Id;
    fn CFRelease(cf: Id);
    fn IOSurfaceCreate(properties: Id) -> Id;
    fn IOSurfaceGetID(buffer: Id) -> u32;
    fn IOSurfaceLookup(csid: u32) -> Id;
    fn IOSurfaceGetWidth(buffer: Id) -> usize;
    fn IOSurfaceGetHeight(buffer: Id) -> usize;
    fn IOSurfaceGetBytesPerRow(buffer: Id) -> usize;
}

// SAFETY: `MTLCreateSystemDefaultDevice` is a stable exported Metal framework
// symbol and returns either null or a retained `MTLDevice` object.
#[link(name = "Metal", kind = "framework")]
#[allow(unsafe_code)]
unsafe extern "C" {
    #[link_name = "MTLCreateSystemDefaultDevice"]
    pub(crate) fn mtl_create_system_default_device() -> Id;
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

pub(crate) fn create_system_default_device() -> Option<Id> {
    // SAFETY: `MTLCreateSystemDefaultDevice` takes no inputs and returns either
    // null or a retained Objective-C object implementing `MTLDevice`. Ownership
    // is adopted and balanced by `release_object` in this backend.
    #[allow(unsafe_code)]
    let device = unsafe { mtl_create_system_default_device() };
    (!device.is_null()).then_some(device)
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

pub(crate) fn send_id1_id(receiver: Id, selector: Sel, arg: Id) -> Id {
    // SAFETY: All module call sites pass a live object, the matching selector,
    // and a live object or null exactly as required by the documented Metal API.
    #[allow(unsafe_code)]
    unsafe {
        msg_id1_id(receiver, selector, arg)
    }
}

pub(crate) fn send_id1_usize(receiver: Id, selector: Sel, arg: usize) -> Id {
    // SAFETY: All module call sites pass a live object and a selector whose sole
    // argument is `NSUInteger` and whose return type is an Objective-C object.
    #[allow(unsafe_code)]
    unsafe {
        msg_id1_usize(receiver, selector, arg)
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

pub(crate) fn send_id2_usize_usize(receiver: Id, selector: Sel, len: usize, options: usize) -> Id {
    // SAFETY: The only use is `MTLDevice newBufferWithLength:options:` on a live
    // device object; both integer arguments exactly match the Metal header ABI.
    #[allow(unsafe_code)]
    unsafe {
        msg_id2_usize_usize(receiver, selector, len, options)
    }
}

pub(crate) fn send_new_buffer_with_bytes(
    receiver: Id,
    selector: Sel,
    ptr: *const c_void,
    len: usize,
    options: usize,
) -> Id {
    // SAFETY: The only use is `MTLDevice newBufferWithBytes:length:options:` on
    // a live device. Callers guarantee `ptr` is readable for `len` bytes during
    // the synchronous copy performed by Metal.
    #[allow(unsafe_code)]
    unsafe {
        msg_id2_ptr_usize_usize(receiver, selector, ptr, len, options)
    }
}

pub(crate) fn send_new_library(
    receiver: Id,
    selector: Sel,
    source: Id,
    options: Id,
    error: *mut Id,
) -> Id {
    // SAFETY: The only use is `MTLDevice newLibraryWithSource:options:error:`.
    // `source` is a live NSString, `options` is null or a valid object, and
    // `error` is a valid writable object-pointer out-parameter for the call.
    #[allow(unsafe_code)]
    unsafe {
        msg_id3_id_id_err(receiver, selector, source, options, error)
    }
}

pub(crate) fn send_new_pipeline_with_error(
    receiver: Id,
    selector: Sel,
    argument: Id,
    error: *mut Id,
) -> Id {
    // SAFETY: The only uses are Metal `new*PipelineStateWith*:error:` methods on
    // a live device with a live function/descriptor and a valid writable error
    // out-pointer for the duration of the call.
    #[allow(unsafe_code)]
    unsafe {
        msg_id2_id_err(receiver, selector, argument, error)
    }
}

pub(crate) fn send_texture2d_descriptor(
    class_object: Id,
    selector: Sel,
    format: usize,
    width: usize,
    height: usize,
    mipmapped: bool,
) -> Id {
    // SAFETY: The receiver is the `MTLTextureDescriptor` class object and the
    // four non-variadic arguments exactly match
    // `+texture2DDescriptorWithPixelFormat:width:height:mipmapped:`.
    #[allow(unsafe_code)]
    unsafe {
        msg_id4_format_width_height_mipmapped(
            class_object,
            selector,
            format,
            width,
            height,
            u8::from(mipmapped),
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

pub(crate) fn send_void1_id(receiver: Id, selector: Sel, arg: Id) {
    // SAFETY: All module call sites pass a live object, a matching selector,
    // and a live object or null exactly as documented for the Metal method.
    #[allow(unsafe_code)]
    unsafe {
        msg_void1_id(receiver, selector, arg);
    }
}

pub(crate) fn send_void1_usize(receiver: Id, selector: Sel, arg: usize) {
    // SAFETY: All module call sites pass a live object and a selector whose
    // sole argument is an `NSUInteger`/enum and whose return type is void.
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

pub(crate) fn send_void1_clear_color(receiver: Id, selector: Sel, color: MtlClearColor) {
    // SAFETY: The only use is `setClearColor:` on a live render-pass color
    // attachment descriptor. `MTLClearColor` is `#[repr(C)]` and passed by value
    // exactly as the arm64 Darwin ABI requires.
    #[allow(unsafe_code)]
    unsafe {
        msg_void1_clear_color(receiver, selector, color);
    }
}

pub(crate) fn send_void3_id_usize_usize(
    receiver: Id,
    selector: Sel,
    object: Id,
    offset: usize,
    index: usize,
) {
    // SAFETY: The only uses are Metal encoder `set*Buffer:offset:atIndex:` on
    // live encoder and buffer objects with byte offsets already validated by
    // the safe HAL before command encoding.
    #[allow(unsafe_code)]
    unsafe {
        msg_void3_id_usize_usize(receiver, selector, object, offset, index);
    }
}

pub(crate) fn send_dispatch(receiver: Id, selector: Sel, grid: MtlSize, group: MtlSize) {
    // SAFETY: The only use is `dispatchThreads:threadsPerThreadgroup:` on a live
    // compute encoder. Both `MTLSize` values are `#[repr(C)]`, non-zero, and
    // validated before encoding.
    #[allow(unsafe_code)]
    unsafe {
        msg_void2_size_size(receiver, selector, grid, group);
    }
}

pub(crate) fn send_draw_indexed_like(
    receiver: Id,
    selector: Sel,
    primitive: usize,
    first: usize,
    vertices: usize,
    instances: usize,
) {
    // SAFETY: The only use is `drawPrimitives:vertexStart:vertexCount:instanceCount:`
    // on a live render encoder. The primitive enum and integer arguments are
    // non-zero/validated by the safe HAL.
    #[allow(unsafe_code)]
    unsafe {
        msg_void4_usize(receiver, selector, primitive, first, vertices, instances);
    }
}

pub(crate) fn send_replace_region(
    receiver: Id,
    selector: Sel,
    region: MtlRegion,
    level: usize,
    bytes: *const c_void,
    bytes_per_row: usize,
) {
    // SAFETY: The only use is `MTLTexture replaceRegion:mipmapLevel:withBytes:bytesPerRow:`.
    // The caller guarantees `bytes` is readable for the full validated region
    // and row stride during this synchronous copy.
    #[allow(unsafe_code)]
    unsafe {
        msg_void4_replace_region(receiver, selector, region, level, bytes, bytes_per_row);
    }
}

pub(crate) fn send_get_bytes(
    receiver: Id,
    selector: Sel,
    bytes: *mut c_void,
    bytes_per_row: usize,
    region: MtlRegion,
    level: usize,
) {
    // SAFETY: The only use is `MTLTexture getBytes:bytesPerRow:fromRegion:mipmapLevel:`.
    // The caller allocates tightly packed writable memory covering the full
    // validated region and row stride for the duration of this synchronous call.
    #[allow(unsafe_code)]
    unsafe {
        msg_void4_get_bytes(receiver, selector, bytes, bytes_per_row, region, level);
    }
}

pub(crate) fn send_usize0(receiver: Id, selector: Sel) -> usize {
    // SAFETY: All module call sites pass a live object and a zero-argument
    // selector whose return type is `NSUInteger`/an NSUInteger-backed enum.
    #[allow(unsafe_code)]
    unsafe {
        msg_usize0(receiver, selector)
    }
}

pub(crate) fn send_cptr0(receiver: Id, selector: Sel) -> *const c_char {
    // SAFETY: The only use is `NSString UTF8String` on a live NSString. The
    // returned NUL-terminated pointer remains valid while the string object is
    // alive and is copied before release.
    #[allow(unsafe_code)]
    unsafe {
        msg_cptr0(receiver, selector)
    }
}

pub(crate) fn send_mut_ptr0(receiver: Id, selector: Sel) -> *mut c_void {
    // SAFETY: The only use is `MTLBuffer contents` on a live shared-storage
    // buffer. The pointer is valid for the buffer's allocation length while the
    // buffer object is retained by its Rust owner.
    #[allow(unsafe_code)]
    unsafe {
        msg_mut_ptr0(receiver, selector)
    }
}

pub(crate) fn release_object(object: Id) {
    if !object.is_null()
        && let Some(sel) = selector(c"release")
    {
        send_void0(object, sel);
    }
}

pub(crate) fn send_new_texture_with_iosurface(
    receiver: Id,
    selector: Sel,
    descriptor: Id,
    iosurface: Id,
    plane: usize,
) -> Id {
    // SAFETY: The only use is `MTLDevice newTextureWithDescriptor:iosurface:plane:`
    // on a live device with a live `MTLTextureDescriptor`, a live `IOSurfaceRef`,
    // and plane 0. Returns null or a retained `MTLTexture` adopted by `OwnedObject`.
    #[allow(unsafe_code)]
    unsafe {
        msg_id3_id_ptr_usize(receiver, selector, descriptor, iosurface, plane)
    }
}

pub(crate) fn send_void2_id_u64(receiver: Id, selector: Sel, event: Id, value: u64) {
    // SAFETY: The only uses are `MTLCommandBuffer encodeSignalEvent:value:` and
    // `encodeWaitForEvent:value:` on a live command buffer and `MTLSharedEvent`.
    #[allow(unsafe_code)]
    unsafe {
        msg_void2_id_u64(receiver, selector, event, value);
    }
}

pub(crate) fn send_void1_u64(receiver: Id, selector: Sel, value: u64) {
    // SAFETY: The only use is `MTLSharedEvent setSignaledValue:` on a live event.
    #[allow(unsafe_code)]
    unsafe {
        msg_void1_u64(receiver, selector, value);
    }
}

pub(crate) fn send_u64_0(receiver: Id, selector: Sel) -> u64 {
    // SAFETY: The only use is `MTLSharedEvent signaledValue` on a live event.
    #[allow(unsafe_code)]
    unsafe {
        msg_u64_0(receiver, selector)
    }
}

fn cf_key_callbacks() -> *const u8 {
    &raw const kCFTypeDictionaryKeyCallBacks
}

fn cf_value_callbacks() -> *const u8 {
    &raw const kCFTypeDictionaryValueCallBacks
}

pub(crate) fn cf_boolean_true() -> Id {
    // SAFETY: `kCFBooleanTrue` is an immutable system-lifetime CoreFoundation
    // singleton pointer constant; callers must not release it.
    #[allow(unsafe_code)]
    unsafe {
        kCFBooleanTrue
    }
}

pub(crate) fn cf_string_utf8(text: &str) -> Id {
    const CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
    let Ok(len) = isize::try_from(text.len()) else {
        return std::ptr::null_mut();
    };
    // SAFETY: `text` is readable for `len` bytes during the synchronous copy;
    // null allocator selects `kCFAllocatorDefault`. Returns null or a +1 retained `CFStringRef`.
    #[allow(unsafe_code)]
    unsafe {
        CFStringCreateWithBytes(
            std::ptr::null(),
            text.as_ptr(),
            len,
            CF_STRING_ENCODING_UTF8,
            0,
        )
    }
}

pub(crate) fn cf_number_i32(value: &i32) -> Id {
    const CF_NUMBER_SINT32_TYPE: isize = 3;
    // SAFETY: `value` points to a live `i32` read synchronously by `CFNumberCreate`;
    // null allocator selects `kCFAllocatorDefault`. Returns null or a +1 retained `CFNumberRef`.
    #[allow(unsafe_code)]
    unsafe {
        CFNumberCreate(
            std::ptr::null(),
            CF_NUMBER_SINT32_TYPE,
            std::ptr::from_ref(value).cast::<c_void>(),
        )
    }
}

pub(crate) fn cf_dict_create(keys: &[Id], values: &[Id]) -> Id {
    debug_assert_eq!(keys.len(), values.len());
    let Ok(count) = isize::try_from(keys.len()) else {
        return std::ptr::null_mut();
    };
    // SAFETY: Both slices have equal length `count`, remain live during the call,
    // and contain retained CoreFoundation objects; callback tables are the system
    // `kCFTypeDictionary*CallBacks` constants. Returns null or a +1 retained `CFDictionaryRef`.
    #[allow(unsafe_code)]
    unsafe {
        CFDictionaryCreate(
            std::ptr::null(),
            keys.as_ptr(),
            values.as_ptr(),
            count,
            cf_key_callbacks(),
            cf_value_callbacks(),
        )
    }
}

pub(crate) fn cf_release(object: Id) {
    if !object.is_null() {
        // SAFETY: Callers transfer ownership of a live +1 retained CF/IOSurface
        // object exactly once (via `CfObject::drop`).
        #[allow(unsafe_code)]
        unsafe {
            CFRelease(object);
        }
    }
}

pub(crate) fn iosurface_create(properties: Id) -> Id {
    // SAFETY: `properties` is a valid non-null `CFDictionaryRef` built with
    // `CFString` keys and `CFNumber` values; returns null or a +1 retained `IOSurfaceRef`.
    #[allow(unsafe_code)]
    unsafe {
        IOSurfaceCreate(properties)
    }
}

pub(crate) fn iosurface_get_id(surface: Id) -> u32 {
    // SAFETY: `surface` is a live `IOSurfaceRef` owned by `CfObject`.
    #[allow(unsafe_code)]
    unsafe {
        IOSurfaceGetID(surface)
    }
}

pub(crate) fn iosurface_lookup(id: u32) -> Id {
    // SAFETY: `IOSurfaceLookup` validates `id` in the kernel and returns null
    // or a +1 retained `IOSurfaceRef` adopted by `CfObject`.
    #[allow(unsafe_code)]
    unsafe {
        IOSurfaceLookup(id)
    }
}

pub(crate) fn iosurface_get_width(surface: Id) -> usize {
    // SAFETY: `surface` is a live `IOSurfaceRef` owned by `CfObject`.
    #[allow(unsafe_code)]
    unsafe {
        IOSurfaceGetWidth(surface)
    }
}

pub(crate) fn iosurface_get_height(surface: Id) -> usize {
    // SAFETY: `surface` is a live `IOSurfaceRef` owned by `CfObject`.
    #[allow(unsafe_code)]
    unsafe {
        IOSurfaceGetHeight(surface)
    }
}

pub(crate) fn iosurface_get_bytes_per_row(surface: Id) -> usize {
    // SAFETY: `surface` is a live `IOSurfaceRef` owned by `CfObject`.
    #[allow(unsafe_code)]
    unsafe {
        IOSurfaceGetBytesPerRow(surface)
    }
}
