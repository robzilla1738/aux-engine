//! Accessibility self-query: reads this process's own AX tree the way a screen reader does.
//!
//! VoiceOver is an accessibility client of the system-wide AX API. This walks the exact same
//! API (`AXUIElementCreateApplication`, `AXUIElementCopyAttributeValue`) against our own pid, so
//! a dump here is the tree the OS is handed — not an echo of our internal state.
//!
//! The AX calls are C functions over CoreFoundation references; every reference is released.

#![allow(unsafe_code)]

use std::ffi::c_void;

type AxElement = *mut c_void;
type CfType = *mut c_void;

// SAFETY: macOS ApplicationServices and CoreFoundation C ABI declarations; callers validate arguments and release returned references.
unsafe extern "C" {
    fn AXUIElementCreateApplication(pid: i32) -> AxElement;
    fn AXUIElementCopyAttributeValue(
        element: AxElement,
        attribute: CfType,
        value: *mut CfType,
    ) -> i32;
    fn CFStringCreateWithCString(allocator: *mut c_void, bytes: *const i8, encoding: u32)
    -> CfType;
    fn CFStringGetCString(string: CfType, buffer: *mut i8, size: isize, encoding: u32) -> u8;
    fn CFArrayGetCount(array: CfType) -> isize;
    fn CFArrayGetValueAtIndex(array: CfType, index: isize) -> *const c_void;
    fn CFGetTypeID(value: CfType) -> usize;
    fn CFStringGetTypeID() -> usize;
    fn CFRelease(value: CfType);
    fn CFRetain(value: CfType) -> CfType;
}

/// UTF-8 encoding constant for CoreFoundation strings.
const UTF8: u32 = 0x0800_0100;

/// One line of the dump: depth, attribute set.
#[derive(Debug, Clone)]
pub struct Line {
    /// Depth in the tree.
    pub depth: u16,
    /// `role`, `label`, `help` and child count, as the system reports them.
    pub text: String,
}

fn cf_string(utf8: &str) -> Option<CfType> {
    let bytes = std::ffi::CString::new(utf8).ok()?;
    // SAFETY: `bytes` is NUL-terminated for the call; the constant is a valid encoding.
    let string = unsafe { CFStringCreateWithCString(std::ptr::null_mut(), bytes.as_ptr(), UTF8) };
    (!string.is_null()).then_some(string)
}

fn attribute_value(element: AxElement, attribute: &str) -> Option<CfType> {
    let name = cf_string(attribute)?;
    let mut value: CfType = std::ptr::null_mut();
    // SAFETY: `element` is live, `name` is a CFString, and `value` is an out-parameter we own.
    let status = unsafe { AXUIElementCopyAttributeValue(element, name, &mut value) };
    // SAFETY: `name` was created above and is not used again.
    unsafe { CFRelease(name) };
    (status == 0 && !value.is_null()).then_some(value)
}

fn read_string(element: AxElement, attribute: &str) -> String {
    let Some(value) = attribute_value(element, attribute) else {
        return String::new();
    };
    // SAFETY: `value` is a live CF object.
    let is_string = unsafe { CFGetTypeID(value) == CFStringGetTypeID() };
    if !is_string {
        // SAFETY: `value` is owned here.
        unsafe { CFRelease(value) };
        return String::new();
    }
    let mut buffer = [0_i8; 512];
    // SAFETY: the buffer is ours and sized; the call writes at most that many bytes.
    let ok = unsafe { CFStringGetCString(value, buffer.as_mut_ptr(), 512, UTF8) };
    // SAFETY: `value` is owned here.
    unsafe { CFRelease(value) };
    if ok == 0 {
        return String::new();
    }
    // SAFETY: the call NUL-terminates the buffer.
    unsafe { std::ffi::CStr::from_ptr(buffer.as_ptr()) }
        .to_string_lossy()
        .into_owned()
}

fn read_element(element: AxElement) -> (String, usize, Vec<AxElement>) {
    let role = read_string(element, "AXRole");
    let label = read_string(element, "AXLabel");
    let help = read_string(element, "AXHelp");
    let title = read_string(element, "AXTitle");
    let description = read_string(element, "AXDescription");
    let value = read_string(element, "AXValue");
    let mut line = format!("role={role}");
    if !label.is_empty() {
        line.push_str(&format!(" label={label:?}"));
    }
    if !title.is_empty() {
        line.push_str(&format!(" title={title:?}"));
    }
    if !description.is_empty() {
        line.push_str(&format!(" desc={description:?}"));
    }
    if !help.is_empty() {
        line.push_str(&format!(" help={help:?}"));
    }
    if !value.is_empty() && value.len() < 80 {
        line.push_str(&format!(" value={value:?}"));
    }
    let mut children = Vec::new();
    if let Some(array) = attribute_value(element, "AXChildren") {
        // SAFETY: `array` is a live CFArray of AX elements.
        let count = unsafe { CFArrayGetCount(array) };
        for index in 0..count {
            // SAFETY: `index` is within the array's count.
            let child = unsafe { CFArrayGetValueAtIndex(array, index) } as AxElement;
            if !child.is_null() {
                // Retain: the array is released before the children are visited.
                // SAFETY: `child` is a live AX element owned by `array`.
                children.push(unsafe { CFRetain(child) } as AxElement);
            }
        }
        // SAFETY: `array` is owned here; the child pointers stay valid while it lived, and the
        // AX objects are process-global.
        unsafe { CFRelease(array) };
    }
    line.push_str(&format!(" children={}", children.len()));
    (line, children.len(), children)
}

/// Walks this process's AX tree and returns it in document order.
#[must_use]
pub fn dump() -> Vec<Line> {
    let mut out = Vec::new();
    // SAFETY: creating an application element for our own pid is always valid.
    let app = unsafe { AXUIElementCreateApplication(std::process::id() as i32) };
    if app.is_null() {
        return out;
    }
    let mut stack: Vec<(u16, AxElement)> = Vec::new();
    let roots = attribute_value(app, "AXWindows").or_else(|| attribute_value(app, "AXChildren"));
    if let Some(windows) = roots {
        // SAFETY: `windows` is a live CFArray.
        let count = unsafe { CFArrayGetCount(windows) };
        for index in (0..count).rev() {
            // SAFETY: `index` is within the array's count.
            let window = unsafe { CFArrayGetValueAtIndex(windows, index) } as AxElement;
            if !window.is_null() {
                // SAFETY: retained by the array until it is released below.
                stack.push((0, unsafe { CFRetain(window) } as AxElement));
            }
        }
        // SAFETY: `windows` is owned here.
        unsafe { CFRelease(windows) };
    }
    // SAFETY: `app` was created above and is owned here.
    unsafe { CFRelease(app) };
    while let Some((depth, element)) = stack.pop() {
        if depth > 12 || out.len() > 400 {
            continue;
        }
        let (text, _, children) = read_element(element);
        out.push(Line { depth, text });
        // SAFETY: `element` was retained (or created) by the caller path above.
        unsafe { CFRelease(element) };
        for child in children.into_iter().rev() {
            stack.push((depth + 1, child));
        }
    }
    out
}
