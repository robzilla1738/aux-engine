//! `TextEncoder` and `TextDecoder` platform objects.
//!
//! Spec: WHATWG Encoding §7 (`TextEncoder`/`TextDecoder`), §7.1
//! (`TextDecoderCommon`), §7.2 (`TextDecoder`), §7.3 (`TextEncoderCommon`),
//! §7.4 (`TextEncoder`), and Web IDL §3.2 (interface objects and prototypes).
//! The label map, BOM handling, and the streaming decode state machines come
//! from `ae-encoding`; this module owns the JavaScript object shape, Web IDL
//! argument conversion, and the per-object streaming state.
//!
//! Object model: an instance is a [`KIND_ORDINARY`] cell branded through
//! `primitive_id` — the same technique `ShadowRealm` uses, because
//! `primitive_id` is unused on ordinary objects. A `TextDecoder` keeps its
//! canonical encoding name in `text`, its `[[fatal]]`, `[[ignoreBOM]]`, and
//! `[[do not flush]]` slots in `iter_index`, the accumulated input bytes in
//! `code_units` (one byte per `u16`), and the byte length of the output already
//! returned in `number`.
//!
//! Streaming replays the accumulated byte stream through a fresh
//! `ae-encoding` decoder and returns only the bytes past the previously
//! returned output length. Decoders are deterministic and hold back only a
//! trailing incomplete sequence, so the earlier output is always a byte prefix
//! of the new output. Replay keeps stateful encodings (`iso-2022-jp`) exact
//! without carrying a non-serializable decoder handle in the cell.

use ae_encoding::{
    DecodeError, Encoding, TextDecodeOptions, TextDecoder, TextDecoderOptions, TextEncoder,
};
use ae_gc::{ExternalHandle, ExternalTypeTag, Gc};

use super::exec_run::fail_gc;
use super::{Fail, Interp, PKey, Val, host};
use crate::buffer::EL_UINT8;
use crate::cell::{
    JsCell, KIND_ARRAY_BUFFER, KIND_DATA_VIEW, KIND_ORDINARY, KIND_SHARED_ARRAY_BUFFER,
    KIND_TYPED_ARRAY,
};

/// Marks a `TextEncoder` instance (WHATWG Encoding §7.4).
const ENCODER_BRAND: u32 = 0x5445_4E43;
/// Marks a `TextDecoder` instance (WHATWG Encoding §7.2).
const DECODER_BRAND: u32 = 0x5444_4543;

/// `[[fatal]]` (WHATWG Encoding §7.2).
const FLAG_FATAL: u32 = 1;
/// `[[ignoreBOM]]` (WHATWG Encoding §7.2).
const FLAG_IGNORE_BOM: u32 = 1 << 1;
/// `[[do not flush]]` (WHATWG Encoding §7.2).
const FLAG_DO_NOT_FLUSH: u32 = 1 << 2;

/// Whether `id` is dispatched by [`call`].
pub(crate) fn owns(id: u32) -> bool {
    (crate::native::N_TEXT_ENCODER_CTOR..=crate::native::N_TEXT_DECODER_DECODE).contains(&id)
}

/// Dispatches the text-codec natives.
pub(crate) fn call<'gc>(
    vm: &mut Interp<'gc>,
    id: u32,
    this: Val<'gc>,
    args: &[Val<'gc>],
    new_target: Val<'gc>,
    construct: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    let arg = |index: usize| args.get(index).copied().unwrap_or_else(Val::undef);
    match id {
        crate::native::N_TEXT_ENCODER_CTOR => vm.text_encoder_construct(construct, new_target),
        crate::native::N_TEXT_ENCODER_ENCODING => vm.text_encoder_encoding(this, construct),
        crate::native::N_TEXT_ENCODER_ENCODE => vm.text_encoder_encode(this, arg(0), construct),
        crate::native::N_TEXT_ENCODER_ENCODE_INTO => {
            vm.text_encoder_encode_into(this, arg(0), arg(1), construct)
        }
        crate::native::N_TEXT_DECODER_CTOR => {
            vm.text_decoder_construct(args, construct, new_target)
        }
        crate::native::N_TEXT_DECODER_ENCODING => vm.text_decoder_encoding(this, construct),
        crate::native::N_TEXT_DECODER_FATAL => vm.text_decoder_fatal(this, construct),
        crate::native::N_TEXT_DECODER_IGNORE_BOM => vm.text_decoder_ignore_bom(this, construct),
        crate::native::N_TEXT_DECODER_DECODE => {
            vm.text_decoder_decode(this, arg(0), arg(1), construct)
        }
        _ => Err(host("unknown text codec native")),
    }
}

impl<'gc> Interp<'gc> {
    // -----------------------------------------------------------------
    // Constructors (WHATWG Encoding §7.2, §7.4)
    // -----------------------------------------------------------------

    pub(crate) fn text_encoder_construct(
        &mut self,
        construct: bool,
        new_target: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !construct {
            return Err(self.type_error("TextEncoder constructor requires 'new'"));
        }
        let object = self.new_object()?;
        let Some(cell) = object.cell else {
            return Err(host("TextEncoder allocation returned no cell"));
        };
        self.scope
            .mutate_cell(cell, |state, _| state.set_primitive_id(ENCODER_BRAND))
            .map_err(fail_gc)?;
        crate::native::apply_new_target(self, object, new_target)
    }

    pub(crate) fn text_decoder_construct(
        &mut self,
        args: &[Val<'gc>],
        construct: bool,
        new_target: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !construct {
            return Err(self.type_error("TextDecoder constructor requires 'new'"));
        }
        let label = args.first().copied().unwrap_or_else(Val::undef);
        let options = args.get(1).copied().unwrap_or_else(Val::undef);
        // Web IDL §3.2.17: arguments convert left to right, so the label
        // (DOMString) converts before the `TextDecoderOptions` dictionary.
        let label = if self.is_undefined(label) {
            "utf-8".to_owned()
        } else {
            self.to_string(label)?
        };
        // TextDecoderOptions members convert in lexicographic order.
        let fatal = self.text_codec_option(options, "fatal")?;
        let ignore_bom = self.text_codec_option(options, "ignoreBOM")?;
        // WHATWG Encoding §7.2 step 1: an unknown label — including the
        // forbidden `replacement` encoding — is a `RangeError`.
        let Some(encoding) = Encoding::for_label_no_replacement(label.as_bytes()) else {
            return Err(self.range_error("The encoding label provided is invalid."));
        };
        let mut flags = 0;
        if fatal {
            flags |= FLAG_FATAL;
        }
        if ignore_bom {
            flags |= FLAG_IGNORE_BOM;
        }
        let name = encoding.name().to_ascii_lowercase();
        let object = self.new_object()?;
        let Some(cell) = object.cell else {
            return Err(host("TextDecoder allocation returned no cell"));
        };
        self.scope
            .mutate_cell(cell, |state, _| {
                state.set_primitive_id(DECODER_BRAND);
                state.set_iter_index(flags);
                state.set_text(name);
            })
            .map_err(fail_gc)?;
        crate::native::apply_new_target(self, object, new_target)
    }

    // -----------------------------------------------------------------
    // `TextEncoder` (WHATWG Encoding §7.3–§7.4)
    // -----------------------------------------------------------------

    pub(crate) fn text_encoder_encoding(
        &mut self,
        this: Val<'gc>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if construct {
            return Err(self.type_error("TextEncoder.prototype.encoding is not a constructor"));
        }
        self.text_encoder_receiver(this)?;
        self.new_string("utf-8")
    }

    pub(crate) fn text_encoder_encode(
        &mut self,
        this: Val<'gc>,
        input: Val<'gc>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if construct {
            return Err(self.type_error("TextEncoder.prototype.encode is not a constructor"));
        }
        self.text_encoder_receiver(this)?;
        // `encode(optional USVString input = "")`: an omitted or explicitly
        // `undefined` argument selects the empty-string default.
        let source = if self.is_undefined(input) {
            String::new()
        } else {
            self.text_codec_usv_string(input)?
        };
        let bytes = TextEncoder::new().encode(&source);
        self.text_codec_new_uint8_array(bytes)
    }

    pub(crate) fn text_encoder_encode_into(
        &mut self,
        this: Val<'gc>,
        source: Val<'gc>,
        destination: Val<'gc>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if construct {
            return Err(self.type_error("TextEncoder.prototype.encodeInto is not a constructor"));
        }
        self.text_encoder_receiver(this)?;
        // `source` is required, so `undefined` converts to "undefined".
        let source = self.text_codec_usv_string(source)?;
        let (buffer, offset, length) = self.text_codec_uint8_destination(destination)?;
        let raw = self.scope.get(buffer).map_err(fail_gc)?.primitive_id();
        if raw == 0 {
            return Err(self.type_error("The destination Uint8Array is detached"));
        }
        let end = offset
            .checked_add(length)
            .ok_or_else(|| self.type_error("The destination Uint8Array is out of bounds"))?;
        let fits = {
            let store = self
                .scope
                .external::<crate::buffer::DataBlock>(
                    ExternalHandle::from_raw(raw),
                    ExternalTypeTag::BACKING_STORE,
                )
                .map_err(fail_gc)?;
            end <= store.len()
        };
        if !fits {
            return Err(self.type_error("The destination Uint8Array is out of bounds"));
        }
        let (read, written) = {
            let store = self
                .scope
                .external_mut::<crate::buffer::DataBlock>(
                    ExternalHandle::from_raw(raw),
                    ExternalTypeTag::BACKING_STORE,
                )
                .map_err(fail_gc)?;
            store.with_bytes_mut(|slice| {
                let Some(dst) = slice.get_mut(offset..end) else {
                    return Err(host("Uint8Array byte span disappeared"));
                };
                let result = TextEncoder::new().encode_into(&source, dst);
                Ok((result.read, result.written))
            })?
        };
        let out = self.new_object()?;
        let Some(cell) = out.cell else {
            return Err(host("encodeInto result allocation returned no cell"));
        };
        // WHATWG Encoding §7.4 (`TextEncoderEncodeIntoResult` member order).
        self.def_val(
            cell,
            &PKey::Str("read".into()),
            Val::number(read as f64),
            true,
            true,
            true,
        )?;
        self.def_val(
            cell,
            &PKey::Str("written".into()),
            Val::number(written as f64),
            true,
            true,
            true,
        )?;
        Ok(out)
    }

    // -----------------------------------------------------------------
    // `TextDecoder` (WHATWG Encoding §7.1–§7.2)
    // -----------------------------------------------------------------

    pub(crate) fn text_decoder_encoding(
        &mut self,
        this: Val<'gc>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if construct {
            return Err(self.type_error("TextDecoder.prototype.encoding is not a constructor"));
        }
        let (_, encoding) = self.text_decoder_receiver(this)?;
        self.new_string(&encoding.name().to_ascii_lowercase())
    }

    pub(crate) fn text_decoder_fatal(
        &mut self,
        this: Val<'gc>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if construct {
            return Err(self.type_error("TextDecoder.prototype.fatal is not a constructor"));
        }
        self.text_decoder_receiver(this)?;
        let flags = self.text_decoder_flags(this)?;
        Ok(Val::bool(flags & FLAG_FATAL != 0))
    }

    pub(crate) fn text_decoder_ignore_bom(
        &mut self,
        this: Val<'gc>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if construct {
            return Err(self.type_error("TextDecoder.prototype.ignoreBOM is not a constructor"));
        }
        self.text_decoder_receiver(this)?;
        let flags = self.text_decoder_flags(this)?;
        Ok(Val::bool(flags & FLAG_IGNORE_BOM != 0))
    }

    pub(crate) fn text_decoder_decode(
        &mut self,
        this: Val<'gc>,
        input: Val<'gc>,
        options: Val<'gc>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if construct {
            return Err(self.type_error("TextDecoder.prototype.decode is not a constructor"));
        }
        // Web IDL: the receiver brand check precedes argument conversion.
        let (cell, encoding) = self.text_decoder_receiver(this)?;
        // Arguments convert left to right: the optional `input` (BufferSource)
        // then the `TextDecodeOptions` dictionary.
        let bytes = if self.is_undefined(input) {
            Vec::new()
        } else {
            self.text_codec_buffer_source(input)?
        };
        let stream = self.text_codec_option(options, "stream")?;
        // The stream getter may re-enter this decoder, so the slots are read
        // only after argument conversion (WHATWG Encoding §7.2 steps 1–3).
        let (flags, pending, emitted) = {
            let state = self.scope.get(cell).map_err(fail_gc)?;
            (
                state.iter_index(),
                state.code_units_slice().to_vec(),
                state.number(),
            )
        };
        let do_not_flush = flags & FLAG_DO_NOT_FLUSH != 0;
        let mut pending = if do_not_flush { pending } else { Vec::new() };
        let emitted = if do_not_flush { emitted } else { 0.0 };
        pending.extend(bytes.iter().map(|byte| u16::from(*byte)));
        let raw: Vec<u8> = pending.iter().map(|unit| *unit as u8).collect();
        let decoder_options = TextDecoderOptions {
            fatal: flags & FLAG_FATAL != 0,
            ignore_bom: flags & FLAG_IGNORE_BOM != 0,
        };
        let mut decoder = TextDecoder::from_encoding(encoding, decoder_options)
            .map_err(|err| host(format!("TextDecoder setup failed: {err}")))?;
        match decoder.decode(&raw, TextDecodeOptions { stream }) {
            Ok(output) => {
                let start = if emitted.is_finite() && emitted >= 0.0 {
                    emitted as usize
                } else {
                    0
                };
                let Some(suffix) = output.get(start..) else {
                    return Err(host(
                        "TextDecoder output is not a prefix of the previous output",
                    ));
                };
                let suffix = suffix.to_owned();
                let stored =
                    (flags & !FLAG_DO_NOT_FLUSH) | if stream { FLAG_DO_NOT_FLUSH } else { 0 };
                // A finished stream (`stream: false`) leaves `[[do not flush]]`
                // clear, so the next call resets anyway; drop the history now
                // instead of retaining a completed response in the cell.
                let (kept, emitted) = if stream {
                    (pending.as_slice(), output.len() as f64)
                } else {
                    (&[][..], 0.0)
                };
                self.text_decoder_store(cell, stored, kept, emitted)?;
                self.new_string(&suffix)
            }
            // WHATWG Encoding §7.2: a fatal malformed sequence throws a
            // `TypeError`; the decoder resets so the next call starts fresh.
            Err(DecodeError::MalformedSequence { .. }) => {
                self.text_decoder_store(cell, flags & !FLAG_DO_NOT_FLUSH, &[], 0.0)?;
                Err(self.type_error("The encoded data was not valid."))
            }
            Err(err) => {
                self.text_decoder_store(cell, flags & !FLAG_DO_NOT_FLUSH, &[], 0.0)?;
                Err(host(format!("TextDecoder failed: {err}")))
            }
        }
    }

    // -----------------------------------------------------------------
    // Shared conversion helpers
    // -----------------------------------------------------------------

    /// Web IDL dictionary member conversion for the boolean options of
    /// `TextDecoder` (Web IDL §3.2.17): a missing, `undefined`, or `null`
    /// dictionary supplies the default; another primitive is a `TypeError`.
    fn text_codec_option(&mut self, options: Val<'gc>, name: &str) -> Result<bool, Fail<'gc>> {
        if self.is_nullish(options) {
            return Ok(false);
        }
        if !self.is_object(options)? {
            return Err(self.type_error("options must be an object"));
        }
        let value = self.get_str(options, name)?;
        self.to_boolean(value)
    }

    /// The USVString conversion of a codec input: every lone surrogate becomes
    /// U+FFFD (Web IDL §3.2.21; WHATWG Encoding §7.4).
    fn text_codec_usv_string(&mut self, value: Val<'gc>) -> Result<String, Fail<'gc>> {
        let units = self.string_units(value)?;
        Ok(String::from_utf16_lossy(&units))
    }

    fn text_encoder_receiver(&mut self, this: Val<'gc>) -> Result<(), Fail<'gc>> {
        let valid = match this.cell {
            Some(cell) => {
                let state = self.scope.get(cell).map_err(fail_gc)?;
                state.kind() == KIND_ORDINARY && state.primitive_id() == ENCODER_BRAND
            }
            None => false,
        };
        if valid {
            Ok(())
        } else {
            Err(self.type_error("TextEncoder method called on incompatible receiver"))
        }
    }

    fn text_decoder_receiver(
        &mut self,
        this: Val<'gc>,
    ) -> Result<(Gc<'gc, JsCell>, &'static Encoding), Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("TextDecoder method called on incompatible receiver"));
        };
        let name = {
            let state = self.scope.get(cell).map_err(fail_gc)?;
            if state.kind() != KIND_ORDINARY || state.primitive_id() != DECODER_BRAND {
                return Err(self.type_error("TextDecoder method called on incompatible receiver"));
            }
            state.text().to_owned()
        };
        let encoding = Encoding::for_label_no_replacement(name.as_bytes())
            .ok_or_else(|| host("TextDecoder carries an unknown encoding"))?;
        Ok((cell, encoding))
    }

    fn text_decoder_flags(&mut self, this: Val<'gc>) -> Result<u32, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("TextDecoder method called on incompatible receiver"));
        };
        Ok(self.scope.get(cell).map_err(fail_gc)?.iter_index())
    }

    fn text_decoder_store(
        &mut self,
        cell: Gc<'gc, JsCell>,
        flags: u32,
        pending: &[u16],
        emitted: f64,
    ) -> Result<(), Fail<'gc>> {
        self.scope
            .mutate_cell(cell, |state, _| {
                state.set_iter_index(flags);
                let units = state.extra_mut().code_units_mut();
                units.clear();
                units.extend_from_slice(pending);
                state.set_number(emitted);
            })
            .map_err(fail_gc)
    }

    /// One `BufferSource` as the byte sequence the decoder consumes
    /// (Web IDL §3.2.25): whole `ArrayBuffer`/`SharedArrayBuffer` views and
    /// the visible byte range of an `ArrayBufferView`.
    pub(super) fn text_codec_buffer_source(
        &mut self,
        input: Val<'gc>,
    ) -> Result<Vec<u8>, Fail<'gc>> {
        let Some(cell) = input.cell else {
            return Err(self.type_error("Value is not an ArrayBuffer or ArrayBufferView"));
        };
        let (kind, element, offset, stored) = {
            let state = self.scope.get(cell).map_err(fail_gc)?;
            (
                state.kind(),
                state.primitive_id(),
                state.number(),
                state.length(),
            )
        };
        match kind {
            KIND_ARRAY_BUFFER | KIND_SHARED_ARRAY_BUFFER => self.text_codec_buffer_bytes(cell),
            KIND_TYPED_ARRAY => {
                let buffer = self
                    .scope
                    .read_field(cell, |state| state.target())
                    .map_err(fail_gc)?
                    .ok_or_else(|| self.type_error("TypedArray has no buffer"))?;
                let bytes = self.text_codec_buffer_bytes(buffer)?;
                let size = crate::buffer::element_size(element) as u64;
                let offset = text_codec_index(offset);
                let count = if stored.is_nan() {
                    (bytes.len() as u64).saturating_sub(offset) / size.max(1)
                } else {
                    text_codec_index(stored)
                };
                Ok(text_codec_slice(bytes, offset, count.saturating_mul(size)))
            }
            KIND_DATA_VIEW => {
                let buffer = self
                    .scope
                    .read_field(cell, |state| state.target())
                    .map_err(fail_gc)?
                    .ok_or_else(|| self.type_error("DataView has no buffer"))?;
                let bytes = self.text_codec_buffer_bytes(buffer)?;
                Ok(text_codec_slice(
                    bytes,
                    text_codec_index(offset),
                    text_codec_index(stored),
                ))
            }
            _ => Err(self.type_error("Value is not an ArrayBuffer or ArrayBufferView")),
        }
    }

    /// The bytes of an attached `ArrayBuffer` or `SharedArrayBuffer`.
    fn text_codec_buffer_bytes(&mut self, buffer: Gc<'gc, JsCell>) -> Result<Vec<u8>, Fail<'gc>> {
        let raw = self.scope.get(buffer).map_err(fail_gc)?.primitive_id();
        if raw == 0 {
            return Err(self.type_error("ArrayBuffer is detached"));
        }
        let store = self
            .scope
            .external::<crate::buffer::DataBlock>(
                ExternalHandle::from_raw(raw),
                ExternalTypeTag::BACKING_STORE,
            )
            .map_err(fail_gc)?;
        Ok(store.to_vec())
    }

    /// Validates the `[AllowShared] Uint8Array` destination of `encodeInto`
    /// and returns its backing buffer, byte offset, and byte length.
    fn text_codec_uint8_destination(
        &mut self,
        destination: Val<'gc>,
    ) -> Result<(Gc<'gc, JsCell>, usize, usize), Fail<'gc>> {
        let Some(cell) = destination.cell else {
            return Err(self.type_error("The destination must be a Uint8Array"));
        };
        let (kind, element, offset, stored) = {
            let state = self.scope.get(cell).map_err(fail_gc)?;
            (
                state.kind(),
                state.primitive_id(),
                state.number(),
                state.length(),
            )
        };
        if kind != KIND_TYPED_ARRAY || element != EL_UINT8 {
            return Err(self.type_error("The destination must be a Uint8Array"));
        }
        let buffer = self
            .scope
            .read_field(cell, |state| state.target())
            .map_err(fail_gc)?
            .ok_or_else(|| self.type_error("Uint8Array has no buffer"))?;
        if self.scope.get(buffer).map_err(fail_gc)?.immutable() {
            return Err(self.type_error("The destination Uint8Array is immutable"));
        }
        let buffer_len = {
            let raw = self.scope.get(buffer).map_err(fail_gc)?.primitive_id();
            if raw == 0 {
                return Err(self.type_error("The destination Uint8Array is detached"));
            }
            let store = self
                .scope
                .external::<crate::buffer::DataBlock>(
                    ExternalHandle::from_raw(raw),
                    ExternalTypeTag::BACKING_STORE,
                )
                .map_err(fail_gc)?;
            store.len() as u64
        };
        let offset = text_codec_index(offset);
        let count = if stored.is_nan() {
            buffer_len.saturating_sub(offset)
        } else {
            text_codec_index(stored)
        };
        Ok((
            buffer,
            usize::try_from(offset).unwrap_or(usize::MAX),
            usize::try_from(count).unwrap_or(usize::MAX),
        ))
    }

    /// A writable `Uint8Array` over `bytes`, using this realm's
    /// `%Uint8Array.prototype%` (WHATWG Encoding §7.4 step 3).
    pub(super) fn text_codec_new_uint8_array(
        &mut self,
        bytes: Vec<u8>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let len = bytes.len();
        let handle = self
            .scope
            .insert_external(
                ExternalTypeTag::BACKING_STORE,
                crate::buffer::DataBlock::owned(bytes),
            )
            .map_err(fail_gc)?;
        let buffer_proto = self.array_buffer_proto;
        let buffer = match self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_ARRAY_BUFFER);
            cell.set_proto(token.field(buffer_proto));
            cell.set_primitive_id(handle.raw());
            cell.set_length(len as f64);
            cell
        }) {
            Ok(cell) => cell,
            Err(fail) => {
                let _ = self.scope.remove_external::<crate::buffer::DataBlock>(
                    handle,
                    ExternalTypeTag::BACKING_STORE,
                );
                return Err(fail);
            }
        };
        self.scope.finalization_register(
            self.buffer_registry,
            buffer.erase(),
            u64::from(handle.raw()),
            None,
            Some(u64::from(handle.raw())),
        );
        let Some(proto) = self
            .typed_protos
            .get(usize::try_from(EL_UINT8).unwrap_or(usize::MAX))
            .copied()
        else {
            return Err(host("Uint8Array prototype is missing"));
        };
        let view = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_TYPED_ARRAY);
            cell.set_proto(token.field(proto));
            cell.set_primitive_id(EL_UINT8);
            cell.set_length(len as f64);
            cell.set_target(token.field(buffer));
            cell
        })?;
        Ok(Val::from_cell(view))
    }
}

/// A non-negative integral internal index as `u64`; other values clamp to zero,
/// which then reads as an empty or fully-clamped byte range.
fn text_codec_index(value: f64) -> u64 {
    if value.is_finite() && value >= 0.0 {
        value as u64
    } else {
        0
    }
}

/// The byte range `offset..offset + length` of `bytes`, clamped to its end.
fn text_codec_slice(bytes: Vec<u8>, offset: u64, length: u64) -> Vec<u8> {
    let end = bytes.len();
    let start = usize::try_from(offset).unwrap_or(usize::MAX).min(end);
    let stop = usize::try_from(offset.saturating_add(length))
        .unwrap_or(usize::MAX)
        .min(end);
    bytes
        .get(start..stop)
        .map(<[u8]>::to_vec)
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use crate::{Realm, VmError};

    fn eval(realm: &mut Realm, source: &str) -> Result<String, VmError> {
        Ok(realm.eval(source)?.value)
    }

    #[test]
    fn encoder_encodes_utf8_and_encodes_into_views() -> Result<(), VmError> {
        let mut realm = Realm::new()?;
        for source in [
            "typeof TextEncoder === 'function'",
            "new TextEncoder().encoding === 'utf-8'",
            "new TextEncoder().encode('A💩').length === 5",
            "Array.from(new TextEncoder().encode('A💩')).join(',') === '65,240,159,146,169'",
            // Optional USVString defaults to the empty string.
            "new TextEncoder().encode().length === 0",
            "new TextEncoder().encode(undefined).length === 0",
            // Lone surrogates convert to U+FFFD before encoding.
            "Array.from(new TextEncoder().encode('\\uD800')).join(',') === '239,191,189'",
            "Object.prototype.toString.call(new TextEncoder()) === '[object TextEncoder]'",
            "TextEncoder.length === 0",
            "TextEncoder.prototype.encode.length === 1",
            "TextEncoder.prototype.encodeInto.length === 2",
        ] {
            assert_eq!(eval(&mut realm, source)?, "true", "{source}");
        }
        let script = "(() => {
            const bytes = new Uint8Array(5);
            const result = new TextEncoder().encodeInto('a💩', bytes);
            return [result.read, result.written, Array.from(bytes).join(',')].join('|');
        })()";
        assert_eq!(eval(&mut realm, script)?, "3|5|97,240,159,146,169");
        // One byte of room accepts only the ASCII prefix; the scalar never splits.
        let script = "(() => {
            const bytes = new Uint8Array(4);
            const result = new TextEncoder().encodeInto('a💩', bytes);
            return [result.read, result.written, Array.from(bytes).join(',')].join('|');
        })()";
        assert_eq!(eval(&mut realm, script)?, "1|1|97,0,0,0");
        // A subarray destination writes at its byte offset in the buffer.
        let script = "(() => {
            const buffer = new ArrayBuffer(8);
            const all = new Uint8Array(buffer);
            const result = new TextEncoder().encodeInto('a💩', all.subarray(2, 5));
            return [result.read, result.written, Array.from(all).join(',')].join('|');
        })()";
        assert_eq!(eval(&mut realm, script)?, "1|1|0,0,97,0,0,0,0,0");
        Ok(())
    }

    #[test]
    fn decoder_resolves_labels_and_options() -> Result<(), VmError> {
        let mut realm = Realm::new()?;
        for source in [
            "new TextDecoder().encoding === 'utf-8'",
            "new TextDecoder(undefined).encoding === 'utf-8'",
            "new TextDecoder('latin1').encoding === 'windows-1252'",
            "new TextDecoder('UTF-8').encoding === 'utf-8'",
            "new TextDecoder('shift_jis').encoding === 'shift_jis'",
            "new TextDecoder('utf-16le').encoding === 'utf-16le'",
            "new TextDecoder().fatal === false",
            "new TextDecoder().ignoreBOM === false",
            "new TextDecoder('utf-8', { fatal: true }).fatal === true",
            "new TextDecoder('utf-8', { ignoreBOM: true }).ignoreBOM === true",
            "new TextDecoder('utf-8', null).fatal === false",
            "Object.prototype.toString.call(new TextDecoder()) === '[object TextDecoder]'",
            "TextDecoder.length === 0",
            // `decode` takes two optional arguments, so its length is zero.
            "TextDecoder.prototype.decode.length === 0",
            "(() => { try { new TextDecoder('utf-32'); return false; } catch (e) { return e instanceof RangeError; } })()",
            "(() => { try { new TextDecoder('replacement'); return false; } catch (e) { return e instanceof RangeError; } })()",
        ] {
            assert_eq!(eval(&mut realm, source)?, "true", "{source}");
        }
        Ok(())
    }

    #[test]
    fn decoder_decodes_utf8_bom_and_legacy_labels() -> Result<(), VmError> {
        let mut realm = Realm::new()?;
        for source in [
            "new TextDecoder().decode(new Uint8Array([0x41, 0x42])) === 'AB'",
            "new TextDecoder().decode(new Uint8Array([0x41]).buffer) === 'A'",
            "new TextDecoder().decode(new DataView(new Uint8Array([0x41, 0x42]).buffer, 1, 1)) === 'B'",
            "new TextDecoder().decode(new Uint8Array([0x41, 0x42, 0x43]).subarray(1, 2)) === 'B'",
            // The BOM is removed only at the start of the stream.
            "new TextDecoder().decode(new Uint8Array([0xEF, 0xBB, 0xBF, 0x41])) === 'A'",
            "new TextDecoder('utf-8', { ignoreBOM: true }).decode(new Uint8Array([0xEF, 0xBB, 0xBF, 0x41])) === '\\uFEFFA'",
            // Malformed input becomes U+FFFD in non-fatal mode.
            "new TextDecoder().decode(new Uint8Array([0x41, 0xC0, 0x42])) === 'A\\uFFFDB'",
            "new TextDecoder('windows-1252').decode(new Uint8Array([0x80])) === '\\u20AC'",
            "new TextDecoder('shift_jis').decode(new Uint8Array([0x83, 0x65])) === 'テ'",
            "new TextDecoder('utf-16le').decode(new Uint8Array([0x41, 0x00])) === 'A'",
            // Fatal mode rejects the same malformed input.
            "(() => { try { new TextDecoder('utf-8', { fatal: true }).decode(new Uint8Array([0xC0])); return false; } catch (e) { return e instanceof TypeError; } })()",
            // A non-BufferSource input is a TypeError.
            "(() => { try { new TextDecoder().decode('AB'); return false; } catch (e) { return e instanceof TypeError; } })()",
            // Options must be a dictionary.
            "(() => { try { new TextDecoder().decode(new Uint8Array(), 5); return false; } catch (e) { return e instanceof TypeError; } })()",
            "(() => { try { new TextDecoder('utf-8', 5); return false; } catch (e) { return e instanceof TypeError; } })()",
        ] {
            assert_eq!(eval(&mut realm, source)?, "true", "{source}");
        }
        Ok(())
    }

    #[test]
    fn decoder_streams_split_scalars_and_keeps_state() -> Result<(), VmError> {
        let mut realm = Realm::new()?;
        let script = "(() => {
            const decoder = new TextDecoder('utf-8');
            const first = decoder.decode(new Uint8Array([0xF0, 0x9F]), { stream: true });
            const second = decoder.decode(new Uint8Array([0x92, 0xA9]), { stream: true });
            const last = decoder.decode();
            return [first === '', second === '💩', last === ''].join('|');
        })()";
        assert_eq!(eval(&mut realm, script)?, "true|true|true");

        let script = "(() => {
            const decoder = new TextDecoder('utf-8');
            const first = decoder.decode(new Uint8Array([0xF0, 0x9F, 0x92, 0xA9, 0x41]), { stream: true });
            const second = decoder.decode(new Uint8Array([0x42]));
            const third = decoder.decode(new Uint8Array([0x43]));
            return [first === '💩A', second === 'B', third === 'C'].join('|');
        })()";
        assert_eq!(eval(&mut realm, script)?, "true|true|true");

        // A stateful legacy encoding keeps its shift state across chunks.
        let script = "(() => {
            const decoder = new TextDecoder('shift_jis');
            const first = decoder.decode(new Uint8Array([0x83]), { stream: true });
            const second = decoder.decode(new Uint8Array([0x65]), { stream: true });
            return [first === '', second === 'テ'].join('|');
        })()";
        assert_eq!(eval(&mut realm, script)?, "true|true");

        // A fatal stream must survive a partial scalar and fail when completed.
        let script = "(() => {
            const decoder = new TextDecoder('utf-8', { fatal: true });
            const first = decoder.decode(new Uint8Array([0xF0]), { stream: true });
            let threw = false;
            try { decoder.decode(new Uint8Array([0x41])); } catch (e) { threw = e instanceof TypeError; }
            return [first === '', threw].join('|');
        })()";
        assert_eq!(eval(&mut realm, script)?, "true|true");
        Ok(())
    }

    #[test]
    fn streaming_is_independent_of_chunk_boundaries() -> Result<(), VmError> {
        let mut realm = Realm::new()?;
        // A BOM and a four-byte scalar split across one-byte chunks still
        // produce exactly the decoded text, and no chunk re-emits a prefix.
        let script = "(() => {
            const source = [0xEF, 0xBB, 0xBF, 0x41, 0xF0, 0x9F, 0x92, 0xA9, 0xC3, 0xA9];
            const decoder = new TextDecoder('utf-8');
            let text = '';
            for (let i = 0; i < source.length; i += 1) {
                text += decoder.decode(new Uint8Array([source[i]]), { stream: true });
            }
            text += decoder.decode();
            return text;
        })()";
        assert_eq!(eval(&mut realm, script)?, "A💩é");

        let script = "(() => {
            const source = [0x83, 0x65, 0x83, 0x4C, 0x83, 0x58, 0x83, 0x67];
            const decoder = new TextDecoder('shift_jis');
            let text = '';
            for (let i = 0; i < source.length; i += 1) {
                text += decoder.decode(new Uint8Array([source[i]]), { stream: true });
            }
            text += decoder.decode();
            return text;
        })()";
        assert_eq!(eval(&mut realm, script)?, "テキスト");
        Ok(())
    }

    #[test]
    fn constructors_require_new_and_methods_brand_check() -> Result<(), VmError> {
        let mut realm = Realm::new()?;
        for source in [
            "(() => { try { TextEncoder(); return false; } catch (e) { return e instanceof TypeError; } })()",
            "(() => { try { TextDecoder(); return false; } catch (e) { return e instanceof TypeError; } })()",
            "(() => { try { new TextEncoder().encode.call({}); return false; } catch (e) { return e instanceof TypeError; } })()",
            "(() => { try { TextEncoder.prototype.encode.call({}); return false; } catch (e) { return e instanceof TypeError; } })()",
            "(() => { try { const d = new TextDecoder(); const f = d.decode; f.call({}); return false; } catch (e) { return e instanceof TypeError; } })()",
            "(() => { try { Object.getOwnPropertyDescriptor(TextDecoder.prototype, 'fatal').get.call({}); return false; } catch (e) { return e instanceof TypeError; } })()",
            "(() => { try { new (Object.getOwnPropertyDescriptor(TextEncoder.prototype, 'encoding').get)(); return false; } catch (e) { return e instanceof TypeError; } })()",
            // Subclass instances keep the brand and the subclass prototype.
            "class Enc extends TextEncoder {}; new Enc().encoding === 'utf-8'",
            "class Dec extends TextDecoder { constructor() { super('windows-1252'); } }; new Dec().encoding === 'windows-1252'",
        ] {
            assert_eq!(eval(&mut realm, source)?, "true", "{source}");
        }
        Ok(())
    }
}
