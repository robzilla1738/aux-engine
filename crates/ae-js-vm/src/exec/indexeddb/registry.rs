//! Where pending requests are kept until their event is delivered.
//!
//! A bulk load places hundreds of thousands of requests. As properties of the
//! realm's one registry object they would stay in it for the life of the
//! document, and every collection after a write to it would read them all. In
//! small arrays, dropped when their requests are done, they do neither.

use std::collections::HashMap;

use super::events::cache_get;
use super::*;
use crate::exec::PKey;

/// Requests in one array.
const CHUNK: u64 = 256;

#[derive(Default)]
pub(crate) struct RequestRegistry {
    /// Request keys handed out.
    next: u64,
    /// Requests each array still holds.
    live: HashMap<u64, u32>,
}

/// The number in a request's registry key, `i<number>`.
fn number_of(key: &str) -> Option<u64> {
    let digits = key.strip_prefix('i')?;
    if digits.bytes().all(|byte| byte.is_ascii_digit()) {
        digits.parse().ok()
    } else {
        None
    }
}

/// Whether `key` names a request.
pub(crate) fn is_request_key(key: &str) -> bool {
    number_of(key).is_some()
}

fn array_name(chunk: u64) -> String {
    format!("idbRequests{chunk}")
}

/// Allocates a request with `build`, given its key, and keeps it.
pub(super) fn keep<'gc>(
    vm: &mut Interp<'gc>,
    build: impl FnOnce(&mut Interp<'gc>, &str) -> Result<Val<'gc>, Fail<'gc>>,
) -> Result<(String, Val<'gc>), Fail<'gc>> {
    let number = vm.idb.registry.next;
    let (chunk, slot) = (number / CHUNK, number % CHUNK);
    let name = array_name(chunk);
    if cache_get(vm, &name)?.cell.is_none() {
        let array = vm.new_array()?;
        let cache = vm.dom_cache_value()?;
        vm.set_str(cache, &name, array, true)?;
    }
    let key = format!("i{number}");
    let request = build(vm, &key)?;
    // Read again: building may have moved it.
    let array = cache_get(vm, &name)?;
    let index = PKey::Index(u32::try_from(slot).map_err(|_| host("request slot"))?);
    vm.create_data_property_or_throw(array, &index, request)?;
    vm.idb.registry.next = number + 1;
    *vm.idb.registry.live.entry(chunk).or_default() += 1;
    // The array before this one takes no more.
    if slot == 0
        && let Some(previous) = chunk.checked_sub(1)
    {
        drop_if_done(vm, previous)?;
    }
    Ok((key, request))
}

/// The pending request `key` names, or `undefined`.
pub(crate) fn pending<'gc>(vm: &mut Interp<'gc>, key: &str) -> Result<Val<'gc>, Fail<'gc>> {
    let Some(number) = number_of(key) else {
        return Ok(Val::undef());
    };
    let array = cache_get(vm, &array_name(number / CHUNK))?;
    if array.cell.is_none() {
        return Ok(Val::undef());
    }
    vm.get_str(array, &(number % CHUNK).to_string())
}

/// Lets go of a request whose events have all been delivered.
pub(super) fn forget<'gc>(vm: &mut Interp<'gc>, key: &str) -> Result<(), Fail<'gc>> {
    if pending(vm, key)?.cell.is_none() {
        return Ok(());
    }
    let Some(number) = number_of(key) else {
        return Ok(());
    };
    let chunk = number / CHUNK;
    let array = cache_get(vm, &array_name(chunk))?;
    vm.set_str(array, &(number % CHUNK).to_string(), Val::undef(), true)?;
    if let Some(live) = vm.idb.registry.live.get_mut(&chunk) {
        *live = live.saturating_sub(1);
    }
    drop_if_done(vm, chunk)
}

/// Drops the array of `chunk` once it is full and everything in it is done.
fn drop_if_done<'gc>(vm: &mut Interp<'gc>, chunk: u64) -> Result<(), Fail<'gc>> {
    let full = vm.idb.registry.next / CHUNK > chunk;
    if full && vm.idb.registry.live.get(&chunk) == Some(&0) {
        vm.idb.registry.live.remove(&chunk);
        let cache = vm.dom_cache_value()?;
        vm.set_str(cache, &array_name(chunk), Val::undef(), true)?;
    }
    Ok(())
}
