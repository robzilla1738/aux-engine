//! C ABI for `libaux_engine`.
//!
//! Tier 1. Each `unsafe` keyword is one export attribute or one validated
//! pointer read or write. Null pointers, short buffers, invalid lengths, and
//! invalid UTF-8 return status codes and do not panic.
//!
//! Each [`aux_engine_eval`] call builds a fresh realm. The ABI has no engine
//! handle, so bindings do not survive across calls.
//!
//! ABI version 2 adds [`aux_engine_contract_version`] and
//! [`aux_engine_host_roundtrip`], which drive the `ae_embed::host` contract from
//! C without exposing any engine type. Version 1 symbols are unchanged.

#![allow(unsafe_code)]

use std::slice;

use ae_base::stack;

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
/// Status: the host contract round trip failed its own self-check.
pub const AUX_ENGINE_CONTRACT_ERROR: i32 = 6;

#[must_use]
// SAFETY: `no_mangle` exports the stable C symbol `aux_engine_abi_version`.
// The function reads no pointers.
#[unsafe(no_mangle)]
pub const extern "C" fn aux_engine_abi_version() -> u32 {
    ae_embed::ABI_VERSION
}

#[must_use]
// SAFETY: `no_mangle` exports the stable C symbol `aux_engine_contract_version`.
// The function reads no pointers.
#[unsafe(no_mangle)]
pub const extern "C" fn aux_engine_contract_version() -> u16 {
    ae_embed::host::CONTRACT_VERSION
}

#[must_use]
// SAFETY: `no_mangle` exports the stable C symbol `aux_engine_host_roundtrip`.
// Every pointer is checked before it is read or written, the frame buffer is a
// local `Vec` that outlives the borrow, and failures return a status code.
#[unsafe(no_mangle)]
pub extern "C" fn aux_engine_host_roundtrip(
    out: *mut u8,
    capacity: usize,
    out_len: *mut usize,
) -> i32 {
    host_roundtrip(out, capacity, out_len)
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
    let Some(value) = eval_on_own_thread(&source) else {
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

/// Evaluates `source` in a fresh realm, on a thread whose stack size is known.
///
/// The caller may be on any thread, with a stack as small as half a mebibyte,
/// and nothing in the ABI says which. The engine stops runaway recursion by
/// measuring against the stack it was told about, so it brings its own.
fn eval_on_own_thread(source: &str) -> Option<String> {
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .stack_size(stack::PAGE_THREAD_BYTES)
            .spawn_scoped(scope, || {
                stack::declare_thread(stack::PAGE_THREAD_BYTES);
                ae_embed::Embed::empty().ok()?.eval_js(source).ok()
            })
            .ok()?
            .join()
            .ok()?
    })
}

const ROUNDTRIP_HTML: &str =
    "<!doctype html><html><body><h1>abi</h1><script>window.n = 1 + 2;</script></body></html>";

#[allow(clippy::too_many_lines)]
fn host_roundtrip(out: *mut u8, capacity: usize, out_len: *mut usize) -> i32 {
    use ae_embed::host::{
        ColourSpace, DamageRect, FrameDesc, Host, HostConfig, NavigateRequest, PixelExtent,
        StepClock, SubmitOutcome, SurfaceDescriptor, ViewportPoints,
    };
    use ae_embed::sdk::PartitionSpec;

    if out_len.is_null() {
        return AUX_ENGINE_NULL_POINTER;
    }
    if capacity > 0 && out.is_null() {
        return AUX_ENGINE_NULL_POINTER;
    }
    let Ok(mut host) = Host::with_clock(HostConfig::default(), Box::new(StepClock::new(10))) else {
        return store_and(out_len, 0, AUX_ENGINE_CONTRACT_ERROR);
    };
    let summary = (|| -> Result<String, ()> {
        let partition = host
            .partition(PartitionSpec::ephemeral("abi"))
            .map_err(|_| ())?;
        let view = host.create_view(partition, None).map_err(|_| ())?;
        let descriptor = SurfaceDescriptor::new(
            1.0,
            ViewportPoints::new(64.0, 48.0),
            PixelExtent::new(64, 48),
            ColourSpace::Srgb,
            true,
        );
        let surface = host.bind_surface(view, descriptor).map_err(|_| ())?;
        host.navigate(
            view,
            NavigateRequest {
                url: "https://abi.example/".to_owned(),
                same_document: false,
                replace: false,
            },
            Some(ROUNDTRIP_HTML),
        )
        .map_err(|_| ())?;
        let mut resolve = |_src: &str| None;
        host.run_scripts(view, &mut resolve).map_err(|_| ())?;
        let value = host.evaluate_now(view, "window.n").map_err(|_| ())?;
        let document = host
            .committed_document(view)
            .map_err(|_| ())?
            .unwrap_or_default();
        let bytes = vec![0_u8; 64 * 48 * 4];
        let damage = [DamageRect::new(0, 0, 64, 48)];
        let frame = FrameDesc::new(document, surface, 1, &bytes)
            .extent(64, 48, 64 * 4)
            .damage(&damage);
        let lease = match host.submit_frame(view, &frame).map_err(|_| ())? {
            SubmitOutcome::Accepted(lease) => lease,
            SubmitOutcome::Coalesced { .. } => return Err(()),
        };
        host.present_frame(view, lease.frame()).map_err(|_| ())?;
        host.release_frame(view, lease).map_err(|_| ())?;
        let stale = host
            .resize_surface(
                view,
                SurfaceDescriptor::new(
                    1.0,
                    ViewportPoints::new(64.0, 48.0),
                    PixelExtent::new(64, 48),
                    ColourSpace::Srgb,
                    true,
                ),
            )
            .map_err(|_| ())?;
        let late = FrameDesc::new(document, surface, 2, &bytes)
            .extent(64, 48, 64 * 4)
            .damage(&damage);
        let stale_rejected = host
            .submit_frame(view, &late)
            .is_err_and(|error| error.is_stale());
        let _ = stale;
        // Typed history rejection before any history exists.
        let history_typed = host
            .back(view)
            .is_err_and(|error| error.is_history_exhausted());
        // Loss is typed, frames are rejected, and recovery mints a generation.
        host.attach_renderer(view, 4_242).map_err(|_| ())?;
        host.report_renderer_loss(view, 4_242).map_err(|_| ())?;
        let lost = host.health(view).is_ok_and(|health| !health.is_live());
        let recovered_view = host.recover_view(view, None).map_err(|_| ())?;
        let recovered = !host.is_live(view) && host.is_live(recovered_view);
        host.close_view(recovered_view).map_err(|_| ())?;
        let revoked = host
            .submit_frame(recovered_view, &late)
            .is_err_and(|error| error.is_revoked() || error.needs_recovery());
        Ok(format!(
            "{{\"contract\":{},\"value\":\"{value}\",\"stale_rejected\":{stale_rejected},\"history_typed\":{history_typed},\"lost\":{lost},\"recovered\":{recovered},\"revoked\":{revoked}}}",
            ae_embed::host::CONTRACT_VERSION
        ))
    })();
    let Ok(summary) = summary else {
        return store_and(out_len, 0, AUX_ENGINE_CONTRACT_ERROR);
    };
    if summary.len() > capacity {
        return store_and(out_len, summary.len(), AUX_ENGINE_TRUNCATED);
    }
    if summary.len() > max_slice_len() {
        return store_and(out_len, 0, AUX_ENGINE_INVALID_LENGTH);
    }
    let stored = store_len(out_len, summary.len());
    if stored != AUX_ENGINE_OK {
        return stored;
    }
    write_bytes(out, summary.as_bytes())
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
