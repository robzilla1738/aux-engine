//! Core Text font enumeration.
//!
//! Every unsafe block is one FFI call or the extern declaration. The rest of
//! `ae-text` cannot name these symbols. Spec: Core Text `CTFontCollection` and
//! `CTFontDescriptor` attribute dictionary.

#![allow(unsafe_code)]

use std::ffi::{c_char, c_void};
use std::ptr;

use crate::discovery::{SystemFont, stretch_from_trait, weight_from_trait};
use crate::error::TextError;

type CfRef = *const c_void;

const UTF8: u32 = 0x0800_0100;
const FLOAT64: isize = 6;
const POSIX_PATH: isize = 0;
const ITALIC_BIT: u32 = 1;

// SAFETY: Core Foundation C ABI. Callers pass a live reference or a null the
// header accepts. Owned returns are released with `CFRelease`.
#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(item: CfRef);
    fn CFGetTypeID(item: CfRef) -> usize;
    fn CFStringGetTypeID() -> usize;
    fn CFNumberGetTypeID() -> usize;
    fn CFDictionaryGetTypeID() -> usize;
    fn CFURLGetTypeID() -> usize;
    fn CFArrayGetCount(array: CfRef) -> isize;
    fn CFArrayGetValueAtIndex(array: CfRef, index: isize) -> CfRef;
    fn CFStringGetLength(string: CfRef) -> isize;
    fn CFStringGetCString(string: CfRef, buffer: *mut c_char, size: isize, encoding: u32) -> u8;
    fn CFNumberGetValue(number: CfRef, kind: isize, value: *mut c_void) -> u8;
    fn CFDictionaryGetValue(dict: CfRef, key: CfRef) -> CfRef;
    fn CFURLCopyFileSystemPath(url: CfRef, style: isize) -> CfRef;
}

// SAFETY: Core Text C ABI. Collections and copied attributes are released with
// `CFRelease`. The static keys are process-lifetime `CFStringRef`s.
#[link(name = "CoreText", kind = "framework")]
unsafe extern "C" {
    fn CTFontCollectionCreateFromAvailableFonts(options: CfRef) -> CfRef;
    fn CTFontCollectionCreateMatchingFontDescriptors(collection: CfRef) -> CfRef;
    fn CTFontDescriptorCopyAttribute(descriptor: CfRef, attribute: CfRef) -> CfRef;
    static kCTFontFamilyNameAttribute: CfRef;
    static kCTFontNameAttribute: CfRef;
    static kCTFontStyleNameAttribute: CfRef;
    static kCTFontURLAttribute: CfRef;
    static kCTFontTraitsAttribute: CfRef;
    static kCTFontWeightTrait: CfRef;
    static kCTFontWidthTrait: CfRef;
    static kCTFontSymbolicTrait: CfRef;
}

pub(crate) fn enumerate() -> Result<Vec<SystemFont>, TextError> {
    let collection = create_collection();
    if collection.is_null() {
        return Err(TextError::DiscoveryFailed);
    }
    let descriptors = matching_descriptors(collection);
    release(collection);
    if descriptors.is_null() {
        return Err(TextError::DiscoveryFailed);
    }
    let count = array_len(descriptors);
    let mut fonts = Vec::new();
    let mut index = 0isize;
    while index < count {
        if let Some(descriptor) = array_at(descriptors, index)
            && let Some(font) = read_descriptor(descriptor)
        {
            fonts.push(font);
        }
        index += 1;
    }
    release(descriptors);
    if fonts.is_empty() {
        Err(TextError::DiscoveryFailed)
    } else {
        Ok(fonts)
    }
}

fn read_descriptor(descriptor: CfRef) -> Option<SystemFont> {
    let family = copy_string(descriptor, family_key())?;
    let postscript = copy_string(descriptor, name_key()).unwrap_or_default();
    let style = copy_string(descriptor, style_key()).unwrap_or_default();
    let path = copy_path(descriptor, url_key())?;
    if path.is_empty() {
        return None;
    }
    let traits = copy_attribute(descriptor, traits_key());
    let (weight, stretch, italic) = trait_triple(traits);
    if !traits.is_null() {
        release(traits);
    }
    Some(SystemFont {
        family,
        postscript,
        style,
        path,
        weight,
        stretch,
        italic,
    })
}

fn trait_triple(traits: CfRef) -> (u16, f64, bool) {
    if traits.is_null() || type_id(traits) != dictionary_type() {
        return (400, 100.0, false);
    }
    let weight = dict_f64(traits, weight_key()).map_or(400, weight_from_trait);
    let stretch = dict_f64(traits, width_key()).map_or(100.0, stretch_from_trait);
    let symbolic = dict_f64(traits, symbolic_key()).unwrap_or(0.0);
    let italic = (round_u32(symbolic) & ITALIC_BIT) != 0;
    (weight, stretch, italic)
}

fn dict_f64(dict: CfRef, key: CfRef) -> Option<f64> {
    let value = dict_get(dict, key);
    if value.is_null() || type_id(value) != number_type() {
        return None;
    }
    number_f64(value)
}

fn copy_string(descriptor: CfRef, key: CfRef) -> Option<String> {
    let value = copy_attribute(descriptor, key);
    if value.is_null() {
        return None;
    }
    let text = if type_id(value) == string_type() {
        cf_string(value)
    } else {
        None
    };
    release(value);
    text
}

fn copy_path(descriptor: CfRef, key: CfRef) -> Option<String> {
    let url = copy_attribute(descriptor, key);
    if url.is_null() || type_id(url) != url_type() {
        if !url.is_null() {
            release(url);
        }
        return None;
    }
    let path = url_path(url);
    release(url);
    if path.is_null() {
        return None;
    }
    let text = cf_string(path);
    release(path);
    text.filter(|path| !path.is_empty())
}

fn cf_string(string: CfRef) -> Option<String> {
    if string.is_null() {
        return None;
    }
    let len = string_len(string);
    let Ok(chars) = usize::try_from(len) else {
        return None;
    };
    let cap = chars.saturating_mul(4).saturating_add(1);
    let mut buffer = vec![0u8; cap];
    let Ok(size) = isize::try_from(buffer.len()) else {
        return None;
    };
    if !copy_utf8(string, &mut buffer, size) {
        return None;
    }
    let end = buffer
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(buffer.len());
    String::from_utf8(buffer[..end].to_vec()).ok()
}

fn round_u32(value: f64) -> u32 {
    if !value.is_finite() || value <= 0.0 {
        return 0;
    }
    let mut rest = value.min(f64::from(u32::MAX));
    let mut scale = 1.0_f64;
    let mut unit = 1u32;
    while rest >= scale * 2.0 && unit <= u32::MAX / 2 {
        scale *= 2.0;
        unit = unit.saturating_mul(2);
    }
    let mut whole = 0u32;
    while scale >= 1.0 {
        if rest >= scale {
            rest -= scale;
            whole = whole.saturating_add(unit);
        }
        scale /= 2.0;
        unit /= 2;
    }
    if rest >= 0.5 {
        whole = whole.saturating_add(1);
    }
    whole
}

fn release(item: CfRef) {
    if item.is_null() {
        return;
    }
    // SAFETY: `item` is a Core Foundation object this module owns or that
    // `CFRelease` accepts. Null was rejected above. The call drops one retain.
    unsafe { CFRelease(item) }
}

fn create_collection() -> CfRef {
    // SAFETY: A null options dictionary is the documented "all fonts" request.
    // The returned collection is owned by the caller and released later.
    unsafe { CTFontCollectionCreateFromAvailableFonts(ptr::null()) }
}

fn matching_descriptors(collection: CfRef) -> CfRef {
    // SAFETY: `collection` came from `CTFontCollectionCreateFromAvailableFonts`
    // and has not been released. The returned array is owned by the caller.
    unsafe { CTFontCollectionCreateMatchingFontDescriptors(collection) }
}

fn array_len(array: CfRef) -> isize {
    // SAFETY: `array` is the owned descriptor array from the collection call.
    unsafe { CFArrayGetCount(array) }
}

fn array_at(array: CfRef, index: isize) -> Option<CfRef> {
    // SAFETY: `index` is in `0..CFArrayGetCount`. The returned pointer is borrowed
    // from the array and is not released by this module.
    let value = unsafe { CFArrayGetValueAtIndex(array, index) };
    if value.is_null() { None } else { Some(value) }
}

fn copy_attribute(descriptor: CfRef, key: CfRef) -> CfRef {
    // SAFETY: `descriptor` is borrowed from the array. `key` is a process-lifetime
    // Core Text attribute constant. The copy is owned and released by the caller.
    unsafe { CTFontDescriptorCopyAttribute(descriptor, key) }
}

fn type_id(item: CfRef) -> usize {
    // SAFETY: `item` is a non-null CFTypeRef produced by the calls above.
    unsafe { CFGetTypeID(item) }
}

fn string_type() -> usize {
    // SAFETY: `CFStringGetTypeID` returns a process-lifetime type tag and takes
    // no object pointer.
    unsafe { CFStringGetTypeID() }
}

fn number_type() -> usize {
    // SAFETY: `CFNumberGetTypeID` returns a process-lifetime type tag.
    unsafe { CFNumberGetTypeID() }
}

fn dictionary_type() -> usize {
    // SAFETY: `CFDictionaryGetTypeID` returns a process-lifetime type tag.
    unsafe { CFDictionaryGetTypeID() }
}

fn url_type() -> usize {
    // SAFETY: `CFURLGetTypeID` returns a process-lifetime type tag.
    unsafe { CFURLGetTypeID() }
}

fn string_len(string: CfRef) -> isize {
    // SAFETY: `string` was checked to be a CFString before this call.
    unsafe { CFStringGetLength(string) }
}

fn copy_utf8(string: CfRef, buffer: &mut [u8], size: isize) -> bool {
    // SAFETY: `buffer` is writable for `size` bytes, which is `buffer.len()`.
    // `CFStringGetCString` writes a NUL-terminated UTF-8 string or returns false
    // without a partial claim the caller treats as failure.
    let ok = unsafe { CFStringGetCString(string, buffer.as_mut_ptr().cast(), size, UTF8) };
    ok != 0
}

fn number_f64(number: CfRef) -> Option<f64> {
    let mut value = 0f64;
    // SAFETY: `value` is a live f64. Type 6 is `kCFNumberFloat64Type`, so Core
    // Foundation writes one float64 into that slot and nothing else.
    let ok = unsafe { CFNumberGetValue(number, FLOAT64, (&raw mut value).cast()) };
    if ok == 0 { None } else { Some(value) }
}

fn dict_get(dict: CfRef, key: CfRef) -> CfRef {
    // SAFETY: `dict` is a CFDictionary from the traits attribute. `key` is a
    // process-lifetime trait name. The result is borrowed from the dictionary.
    unsafe { CFDictionaryGetValue(dict, key) }
}

fn url_path(url: CfRef) -> CfRef {
    // SAFETY: `url` is a CFURL copied from the descriptor. Style 0 is
    // `kCFURLPOSIXPathStyle`. The returned string is owned by the caller.
    unsafe { CFURLCopyFileSystemPath(url, POSIX_PATH) }
}

fn family_key() -> CfRef {
    // SAFETY: `kCTFontFamilyNameAttribute` is an immortal CFString constant.
    unsafe { kCTFontFamilyNameAttribute }
}

fn name_key() -> CfRef {
    // SAFETY: `kCTFontNameAttribute` is the immortal PostScript-name constant.
    unsafe { kCTFontNameAttribute }
}

fn style_key() -> CfRef {
    // SAFETY: `kCTFontStyleNameAttribute` is an immortal CFString constant.
    unsafe { kCTFontStyleNameAttribute }
}

fn url_key() -> CfRef {
    // SAFETY: `kCTFontURLAttribute` is an immortal CFString constant.
    unsafe { kCTFontURLAttribute }
}

fn traits_key() -> CfRef {
    // SAFETY: `kCTFontTraitsAttribute` is an immortal CFString constant.
    unsafe { kCTFontTraitsAttribute }
}

fn weight_key() -> CfRef {
    // SAFETY: `kCTFontWeightTrait` is an immortal CFString constant.
    unsafe { kCTFontWeightTrait }
}

fn width_key() -> CfRef {
    // SAFETY: `kCTFontWidthTrait` is an immortal CFString constant.
    unsafe { kCTFontWidthTrait }
}

fn symbolic_key() -> CfRef {
    // SAFETY: `kCTFontSymbolicTrait` is an immortal CFString constant.
    unsafe { kCTFontSymbolicTrait }
}
