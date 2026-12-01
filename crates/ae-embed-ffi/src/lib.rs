//! C ABI for `libaux_engine`.
//!
//! Tier 1. Each `unsafe` keyword is one export attribute or one validated
//! pointer read or write. Null pointers, short buffers, invalid lengths, and
//! invalid UTF-8 return status codes and do not panic.
//!
//! Each [`aux_engine_eval`] call builds a fresh realm. The ABI has no engine
//! handle, so bindings do not survive across calls.

#![allow(unsafe_code)]

use std::slice;

/// Status: the value was written and `out_len` is its byte length.
pub const AUX_ENGINE_OK: i32 = 0;
/// Status: a required pointer was null.
pub const AUX_ENGINE_NULL_POINTER: i32 = 1;
/// Status: the expression was not UTF-8.
pub const AUX_ENGINE_INVALID_UTF8: i32 = 2;
/// Status: `capacity` is smaller than the value. `out_len` is the needed size.
pub const AUX_ENGINE_TRUNCATED: i32 = 3;
/// Status: the expression failed or the devtools session could not be opened.
pub const AUX_ENGINE_EVAL_ERROR: i32 = 4;
/// Status: a length cannot form a slice (`isize::MAX` bytes or fewer).
pub const AUX_ENGINE_INVALID_LENGTH: i32 = 5;

#[must_use]
// SAFETY: `no_mangle` exports the stable C symbol `aux_engine_abi_version`.
// The function reads no pointers.
#[unsafe(no_mangle)]
pub const extern "C" fn aux_engine_abi_version() -> u32 {
    ae_embed::ABI_VERSION
}

#[must_use]
// SAFETY: `no_mangle` exports the stable C symbol `aux_engine_eval`.
// Every pointer is checked before it is read or written. Failures return a
// status code.
#[unsafe(no_mangle)]
pub extern "C" fn aux_engine_eval(
    expression: *const u8,
    expression_len: usize,
    out: *mut u8,
    capacity: usize,
    out_len: *mut usize,
) -> i32 {
    eval_expression(expression, expression_len, out, capacity, out_len)
}

fn eval_expression(
    expression: *const u8,
    expression_len: usize,
    out: *mut u8,
    capacity: usize,
    out_len: *mut usize,
) -> i32 {
    if out_len.is_null() {
        return AUX_ENGINE_NULL_POINTER;
    }
    if capacity > 0 && out.is_null() {
        return AUX_ENGINE_NULL_POINTER;
    }
    let source = match owned_expression(expression, expression_len) {
        Ok(source) => source,
        Err(status) => return status,
    };
    let Ok(mut embed) = ae_embed::Embed::empty() else {
        return store_and(out_len, 0, AUX_ENGINE_EVAL_ERROR);
    };
    let Ok(value) = embed.eval_js(&source) else {
        return store_and(out_len, 0, AUX_ENGINE_EVAL_ERROR);
    };
    if value.len() > capacity {
        return store_and(out_len, value.len(), AUX_ENGINE_TRUNCATED);
    }
    if value.len() > max_slice_len() {
        return store_and(out_len, 0, AUX_ENGINE_INVALID_LENGTH);
    }
    let stored = store_len(out_len, value.len());
    if stored != AUX_ENGINE_OK {
        return stored;
    }
    write_bytes(out, value.as_bytes())
}

fn store_and(slot: *mut usize, value: usize, status: i32) -> i32 {
    let stored = store_len(slot, value);
    if stored == AUX_ENGINE_OK {
        status
    } else {
        stored
    }
}

fn owned_expression(ptr: *const u8, len: usize) -> Result<String, i32> {
    if ptr.is_null() {
        return Err(AUX_ENGINE_NULL_POINTER);
    }
    if len > max_slice_len() {
        return Err(AUX_ENGINE_INVALID_LENGTH);
    }
    // SAFETY: `ptr` is non-null and `len` is at most `isize::MAX`. The caller
    // keeps those bytes readable for this call. `u8` alignment is 1. A zero
    // `len` does not load through `ptr`.
    let bytes = unsafe { slice::from_raw_parts(ptr, len) };
    match std::str::from_utf8(bytes) {
        Ok(text) => Ok(text.to_owned()),
        Err(_) => Err(AUX_ENGINE_INVALID_UTF8),
    }
}

fn store_len(slot: *mut usize, value: usize) -> i32 {
    if slot.is_null() {
        return AUX_ENGINE_NULL_POINTER;
    }
    // SAFETY: `slot` is non-null. The caller provides a writable `usize` that
    // this call does not alias.
    unsafe {
        slot.write(value);
    }
    AUX_ENGINE_OK
}

fn write_bytes(ptr: *mut u8, bytes: &[u8]) -> i32 {
    if bytes.is_empty() {
        return AUX_ENGINE_OK;
    }
    if ptr.is_null() {
        return AUX_ENGINE_NULL_POINTER;
    }
    if bytes.len() > max_slice_len() {
        return AUX_ENGINE_INVALID_LENGTH;
    }
    // SAFETY: `ptr` is non-null and `bytes.len()` is at most `isize::MAX`.
    // The caller guarantees that many writable bytes. The copy uses that length.
    let destination = unsafe { slice::from_raw_parts_mut(ptr, bytes.len()) };
    destination.copy_from_slice(bytes);
    AUX_ENGINE_OK
}

fn max_slice_len() -> usize {
    match usize::try_from(isize::MAX) {
        Ok(value) => value,
        Err(_) => usize::MAX,
    }
}
