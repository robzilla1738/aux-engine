//! `crypto.subtle.digest` (Web Cryptography API Level 2 §32.3.1).
//!
//! The first slice of `SubtleCrypto`: one-shot SHA-1, SHA-256, SHA-384, and
//! SHA-512 over a `BufferSource`. The bytes are hashed by
//! [`ae_storage::crypto::digest_bytes`]. Key import, signatures, and the
//! remaining algorithms stay out of this module until they have the same
//! kind of vector test.
//!
//! `Crypto` and `SubtleCrypto` are ordinary objects branded through
//! `primitive_id`, the same slot `TextEncoder` uses. A method call whose
//! receiver does not carry the `SubtleCrypto` brand throws `TypeError`
//! before a promise exists. Algorithm and data failures reject the returned
//! promise.

use ae_gc::external_table::ExternalTypeTag;
use ae_gc::{ExternalHandle, Gc, GcError, GcScope};
use ae_storage::crypto::{DigestAlgorithm, digest_bytes};

use super::exec_run::fail_gc;
use super::{Fail, Interp, Val, host};
use crate::cell::{
    JsCell, KIND_ARRAY_BUFFER, KIND_DATA_VIEW, KIND_ORDINARY, KIND_SHARED_ARRAY_BUFFER,
    KIND_TYPED_ARRAY, Key,
};
use crate::native::{SYM_TO_STRING_TAG, def_gc, def_gc_key, make_fn};

/// `SubtleCrypto.digest`. The 3180 block sits in the unused gap before the
/// event-handler bases at 3220.
pub(crate) const N_SUBTLE_DIGEST: u32 = 3180;

/// `primitive_id` brand of the realm's `crypto` object.
const CRYPTO_BRAND: u32 = 0x4352_5950;
/// `primitive_id` brand of the realm's `crypto.subtle` object.
const SUBTLE_BRAND: u32 = 0x5355_4254;

/// Whether `id` is dispatched by [`call`].
pub(crate) fn owns(id: u32) -> bool {
    id == N_SUBTLE_DIGEST
}

/// Dispatches `SubtleCrypto` natives.
pub(crate) fn call<'gc>(
    vm: &mut Interp<'gc>,
    id: u32,
    this: Val<'gc>,
    args: &[Val<'gc>],
    construct: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    let arg = |index: usize| args.get(index).copied().unwrap_or_else(Val::undef);
    match id {
        N_SUBTLE_DIGEST => digest(vm, this, arg(0), arg(1), construct),
        _ => Err(host("unknown subtle crypto native")),
    }
}

/// Installs `crypto` and `crypto.subtle` on the realm global.
pub(crate) fn install<'gc>(
    scope: &mut GcScope<'gc>,
    global: Gc<'gc, JsCell>,
    object_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
) -> Result<(), GcError> {
    let crypto = ordinary(scope, object_proto)?;
    scope.mutate_cell(crypto, |cell, _| cell.primitive_id = CRYPTO_BRAND)?;
    def_tag(scope, crypto, string_proto, "Crypto")?;

    let subtle = ordinary(scope, object_proto)?;
    scope.mutate_cell(subtle, |cell, _| cell.primitive_id = SUBTLE_BRAND)?;
    def_tag(scope, subtle, string_proto, "SubtleCrypto")?;
    let digest = make_fn(scope, "digest", 2, N_SUBTLE_DIGEST, function_proto, false)?;
    def_gc(scope, subtle, "digest", digest, true, true, true)?;
    def_gc(scope, crypto, "subtle", subtle, true, true, true)?;
    def_gc(scope, global, "crypto", crypto, true, true, true)?;
    Ok(())
}

/// `SubtleCrypto.digest(algorithm, data)`.
///
/// Spec: Web Cryptography API Level 2 §14.2 and §32.3.1. The brand check is
/// the Web IDL `this` conversion and throws. The operation itself returns a
/// promise: an unknown algorithm rejects with `NotSupportedError`, and a
/// value that is not a `BufferSource` rejects with `TypeError`.
fn digest<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    algorithm: Val<'gc>,
    data: Val<'gc>,
    construct: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    if construct {
        return Err(vm.type_error("SubtleCrypto.digest is not a constructor"));
    }
    if !is_subtle(vm, this)? {
        return Err(vm.type_error("Illegal invocation"));
    }
    promise_of(vm, |vm| {
        let name = algorithm_name(vm, algorithm)?;
        let Some(normalized) = normalize_digest(&name) else {
            let reason =
                vm.dom_exception_value("NotSupportedError", "Unrecognized digest algorithm")?;
            return Err(Fail::Throw(reason));
        };
        let Some(bytes) = buffer_source(vm, data)? else {
            return Err(vm.type_error("SubtleCrypto.digest requires a BufferSource"));
        };
        let hashed = digest_bytes(normalized, &bytes);
        let buffer = new_array_buffer(vm, hashed.as_bytes().to_vec())?;
        Ok(Val::from_cell(buffer))
    })
}

fn is_subtle<'gc>(vm: &Interp<'gc>, this: Val<'gc>) -> Result<bool, Fail<'gc>> {
    let Some(cell) = this.cell() else {
        return Ok(false);
    };
    if vm.kind(cell)? != KIND_ORDINARY {
        return Ok(false);
    }
    let brand = vm.scope.get(cell).map_err(fail_gc)?.primitive_id;
    Ok(brand == SUBTLE_BRAND)
}

/// Algorithm name from a DOMString or an algorithm dictionary's `name`.
fn algorithm_name<'gc>(vm: &mut Interp<'gc>, algorithm: Val<'gc>) -> Result<String, Fail<'gc>> {
    if vm.is_string(algorithm)? {
        return vm.to_string(algorithm);
    }
    if vm.is_object(algorithm)? {
        let name = vm.get_str(algorithm, "name")?;
        if vm.is_undefined(name) {
            return Err(vm.type_error("Algorithm object is missing a name"));
        }
        return vm.to_string(name);
    }
    Err(vm.type_error("Algorithm identifier must be a string or an object"))
}

/// Spec names, compared ASCII-case-insensitively. `SHA-1` stays the legacy
/// digest; unrecognized names are `NotSupportedError` at the call site.
fn normalize_digest(name: &str) -> Option<DigestAlgorithm> {
    match name.to_ascii_lowercase().as_str() {
        "sha-1" => Some(DigestAlgorithm::Sha1Legacy),
        "sha-256" => Some(DigestAlgorithm::Sha256),
        "sha-384" => Some(DigestAlgorithm::Sha384),
        "sha-512" => Some(DigestAlgorithm::Sha512),
        _ => None,
    }
}

fn promise_of<'gc>(
    vm: &mut Interp<'gc>,
    work: impl FnOnce(&mut Interp<'gc>) -> Result<Val<'gc>, Fail<'gc>>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let promise = vm.new_async_promise()?;
    match work(vm) {
        Ok(value) => vm.resolve_promise(promise, value)?,
        Err(Fail::Throw(reason)) => vm.reject_promise(promise, reason)?,
        Err(fail @ Fail::Host(_)) => return Err(fail),
    }
    Ok(Val::from_cell(promise))
}

fn ordinary<'gc>(
    scope: &mut GcScope<'gc>,
    proto: Gc<'gc, JsCell>,
) -> Result<Gc<'gc, JsCell>, GcError> {
    let cell = scope.alloc(JsCell::ordinary())?;
    scope.write_field(cell, |value| &value.proto, Some(proto))?;
    Ok(cell)
}

fn def_tag<'gc>(
    scope: &mut GcScope<'gc>,
    obj: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    text: &str,
) -> Result<(), GcError> {
    let tag = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(crate::cell::KIND_STRING);
        cell.extensible = false;
        text.clone_into(&mut cell.text);
        cell.proto = token.field(string_proto);
        cell
    })?;
    def_gc_key(
        scope,
        obj,
        Key::Sym(SYM_TO_STRING_TAG),
        tag,
        false,
        false,
        true,
    )
}

fn new_array_buffer<'gc>(
    vm: &mut Interp<'gc>,
    bytes: Vec<u8>,
) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
    let len = bytes.len() as f64;
    let handle = vm
        .scope
        .insert_external(ExternalTypeTag::BACKING_STORE, bytes)
        .map_err(fail_gc)?;
    let proto = vm.array_buffer_proto;
    let cell = vm.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_ARRAY_BUFFER);
        cell.proto = token.field(proto);
        cell.primitive_id = handle.raw();
        cell.length = len;
        cell
    })?;
    vm.scope.finalization_register(
        vm.buffer_registry,
        cell.erase(),
        u64::from(handle.raw()),
        None,
        Some(u64::from(handle.raw())),
    );
    Ok(cell)
}

fn array_buffer_bytes<'gc>(vm: &Interp<'gc>, cell: Gc<'gc, JsCell>) -> Result<Vec<u8>, Fail<'gc>> {
    let handle = vm.scope.get(cell).map_err(fail_gc)?.primitive_id;
    if handle == 0 {
        return Ok(Vec::new());
    }
    vm.scope
        .external::<Vec<u8>>(
            ExternalHandle::from_raw(handle),
            ExternalTypeTag::BACKING_STORE,
        )
        .cloned()
        .map_err(fail_gc)
}

/// Bytes of a Web IDL `BufferSource`, or `None` when `value` is not one.
///
/// A detached buffer or an out-of-range view is a `TypeError`.
fn buffer_source<'gc>(vm: &mut Interp<'gc>, value: Val<'gc>) -> Result<Option<Vec<u8>>, Fail<'gc>> {
    let Some(cell) = value.cell() else {
        return Ok(None);
    };
    let kind = vm.kind(cell)?;
    match kind {
        KIND_ARRAY_BUFFER | KIND_SHARED_ARRAY_BUFFER => {
            let handle = vm.scope.get(cell).map_err(fail_gc)?.primitive_id;
            if handle == 0 {
                return Err(vm.type_error("Cannot digest a detached ArrayBuffer"));
            }
            Ok(Some(array_buffer_bytes(vm, cell)?))
        }
        KIND_TYPED_ARRAY | KIND_DATA_VIEW => {
            let target = vm
                .scope
                .read_field(cell, |object| &object.target)
                .map_err(fail_gc)?;
            let Some(buffer) = target else {
                return Err(vm.type_error("Cannot digest a detached view"));
            };
            let handle = vm.scope.get(buffer).map_err(fail_gc)?.primitive_id;
            if handle == 0 {
                return Err(vm.type_error("Cannot digest a detached view"));
            }
            let bytes = array_buffer_bytes(vm, buffer)?;
            let (offset, length) = if kind == KIND_DATA_VIEW {
                let view = vm.scope.get(cell).map_err(fail_gc)?;
                (view.number, view.length)
            } else {
                let (offset, element, count) = {
                    let view = vm.scope.get(cell).map_err(fail_gc)?;
                    (view.number, view.primitive_id, view.length)
                };
                let size = crate::buffer::element_size(element) as f64;
                let count = if count.is_nan() {
                    (bytes.len() as f64 - offset) / size
                } else {
                    count
                };
                (offset, count * size)
            };
            let start = to_offset(offset);
            let end = to_offset(offset + length);
            if start > end || end > bytes.len() {
                return Err(vm.type_error("Cannot digest an out-of-range view"));
            }
            Ok(Some(bytes[start..end].to_vec()))
        }
        _ => Ok(None),
    }
}

fn to_offset(value: f64) -> usize {
    if !value.is_finite() || value <= 0.0 {
        0
    } else {
        value as usize
    }
}

#[cfg(test)]
mod tests {
    use crate::{Realm, VmError};

    fn eval(realm: &mut Realm, source: &str) -> Result<String, VmError> {
        Ok(realm.eval(source)?.value)
    }

    #[test]
    fn subtle_digest_matches_the_fips_abc_vectors() -> Result<(), VmError> {
        let mut realm = Realm::new()?;
        eval(
            &mut realm,
            r"
            function hex(buffer) {
              var view = new Uint8Array(buffer);
              var parts = [];
              for (var i = 0; i < view.length; i++) {
                var byte = view[i].toString(16);
                parts.push(byte.length === 1 ? '0' + byte : byte);
              }
              return parts.join('');
            }
            var sha256 = 'pending';
            var sha1 = 'pending';
            var rejected = 'pending';
            var bytes = new Uint8Array([97, 98, 99]);
            crypto.subtle.digest('SHA-256', bytes).then(
              function (buffer) { sha256 = hex(buffer); },
              function (error) { sha256 = 'err:' + error.name; }
            );
            crypto.subtle.digest({ name: 'SHA-1' }, bytes).then(
              function (buffer) { sha1 = hex(buffer); },
              function (error) { sha1 = 'err:' + error.name; }
            );
            crypto.subtle.digest('nope', bytes).then(
              function () { rejected = 'ok'; },
              function (error) { rejected = error.name; }
            );
            ",
        )?;
        assert_eq!(
            eval(&mut realm, "sha256")?,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            eval(&mut realm, "sha1")?,
            "a9993e364706816aba3e25717850c26c9cd0d89d"
        );
        assert_eq!(eval(&mut realm, "rejected")?, "NotSupportedError");
        assert_eq!(
            eval(
                &mut realm,
                "typeof crypto.subtle.digest === 'function' && crypto.subtle.digest.length === 2"
            )?,
            "true"
        );
        assert_eq!(
            eval(
                &mut realm,
                "try { crypto.subtle.digest.call({}, 'SHA-256', new Uint8Array([1])); 'none'; } catch (error) { error.name; }"
            )?,
            "TypeError"
        );
        Ok(())
    }
}
