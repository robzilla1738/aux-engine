//! `Intl.Segmenter` — ECMA-402 §19 (Segmenter Objects), backed by the UAX #29
//! rule, dictionary and LSTM segmenters in `icu_segmenter`.
//!
//! A %Segments% object keeps the segmented string cell in its `target` edge
//! and the boundary table in `flags`; a %SegmentIterator% keeps its
//! %Segments% object in `home` and the next segment ordinal in `iter_index`.

use ae_gc::{Gc, GcError};
use icu_locale::Locale;
use icu_segmenter::options::{SentenceBreakOptions, WordBreakOptions};
use icu_segmenter::{GraphemeClusterSegmenter, SentenceSegmenter, WordSegmenter};

use super::{
    Boot, Call, N_INTL_BASE, Slots, canonicalize_locale_list, create_instance, get_locale_matcher,
    get_options_object, get_string_option, home_of, intrinsic, require_slots, resolve_locale,
    set_slots, set_string, slot, supported_locales_of,
};
use crate::cell::{JsCell, KIND_INTL, Key};
use crate::exec::{Fail, Interp, Val, fail_gc};
use crate::native::{self, SYM_ITERATOR};

pub(crate) const SVC_SEGMENTER: u32 = 6;
/// Brand of %Segments% objects (ECMA-402 §19.5).
const SVC_SEGMENTS: u32 = 60;
/// Brand of %SegmentIterator% objects (ECMA-402 §19.6).
const SVC_SEGMENT_ITERATOR: u32 = 61;
const N_BASE: u32 = N_INTL_BASE + 600;
const N_CTOR: u32 = N_BASE;
const N_SUPPORTED_LOCALES_OF: u32 = N_BASE + 1;
const N_SEGMENT: u32 = N_BASE + 2;
const N_RESOLVED_OPTIONS: u32 = N_BASE + 3;
const N_CONTAINING: u32 = N_BASE + 4;
const N_ITERATOR: u32 = N_BASE + 5;
const N_NEXT: u32 = N_BASE + 6;
pub(super) const N_END: u32 = N_BASE + 100;

const SEGMENTS_PROTO: &str = "%SegmentsPrototype%";
const SEGMENT_ITERATOR_PROTO: &str = "%SegmentIteratorPrototype%";

/// Width of one boundary record: the UTF-16 offset (8 hex digits) and the
/// word-like flag of the segment that starts there.
const RECORD: usize = 9;

/// Installs `Intl.Segmenter`, %SegmentsPrototype% and
/// %SegmentIteratorPrototype% (ECMA-402 §19.2–§19.6).
pub(super) fn install<'gc>(boot: &mut Boot<'_, 'gc>, intl: Gc<'gc, JsCell>) -> Result<(), GcError> {
    let (ctor, proto) = boot.service(intl, "Segmenter", 0, N_CTOR)?;
    boot.method(ctor, "supportedLocalesOf", 1, N_SUPPORTED_LOCALES_OF)?;
    boot.tag(proto, "Intl.Segmenter")?;
    boot.method(proto, "segment", 1, N_SEGMENT)?;
    boot.method(proto, "resolvedOptions", 0, N_RESOLVED_OPTIONS)?;

    let segments = boot.object(boot.object_proto)?;
    boot.method(segments, "containing", 1, N_CONTAINING)?;
    let iterator = boot.function("[Symbol.iterator]", 0, N_ITERATOR, false)?;
    native::def_gc_key(
        boot.scope,
        segments,
        Key::Sym(SYM_ITERATOR),
        iterator,
        true,
        false,
        true,
    )?;
    native::def_gc(
        boot.scope,
        boot.holder,
        SEGMENTS_PROTO,
        segments,
        true,
        false,
        true,
    )?;

    let segment_iterator = boot.object(boot.iterator_proto)?;
    boot.method(segment_iterator, "next", 0, N_NEXT)?;
    boot.tag(segment_iterator, "Segmenter String Iterator")?;
    native::def_gc(
        boot.scope,
        boot.holder,
        SEGMENT_ITERATOR_PROTO,
        segment_iterator,
        true,
        false,
        true,
    )
}

/// Computes the boundary table of `text`: one record per segment start.
///
/// Spec: ECMA-402 §19.8.1 FindBoundary, evaluated for the whole string.
fn boundaries(locale: &str, granularity: &str, text: &str) -> Result<String, &'static str> {
    let locale = locale.parse::<Locale>().unwrap_or(Locale::UNKNOWN);
    let mut breaks: Vec<(usize, bool)> = Vec::new();
    match granularity {
        "word" => {
            let mut options = WordBreakOptions::default();
            options.content_locale = Some(&locale.id);
            let segmenter = WordSegmenter::try_new_auto(options)
                .map_err(|_| "word segmentation data is unavailable")?;
            let mut previous = 0;
            for (end, kind) in segmenter
                .as_borrowed()
                .segment_str(text)
                .iter_with_word_type()
            {
                if end > previous {
                    breaks.push((previous, kind.is_word_like()));
                    previous = end;
                }
            }
        }
        "sentence" => {
            let mut options = SentenceBreakOptions::default();
            options.content_locale = Some(&locale.id);
            let segmenter = SentenceSegmenter::try_new(options)
                .map_err(|_| "sentence segmentation data is unavailable")?;
            let mut previous = 0;
            for end in segmenter.as_borrowed().segment_str(text) {
                if end > previous {
                    breaks.push((previous, false));
                    previous = end;
                }
            }
        }
        _ => {
            let mut previous = 0;
            for end in GraphemeClusterSegmenter::new().segment_str(text) {
                if end > previous {
                    breaks.push((previous, false));
                    previous = end;
                }
            }
        }
    }
    let mut table = String::with_capacity(breaks.len() * RECORD);
    let (mut byte, mut unit) = (0usize, 0usize);
    for (start, word_like) in breaks {
        unit += text
            .get(byte..start)
            .map_or(0, |gap| gap.encode_utf16().count());
        byte = start;
        use std::fmt::Write as _;
        let _ = write!(table, "{unit:08x}{}", if word_like { '1' } else { '0' });
    }
    Ok(table)
}

/// One decoded boundary record.
struct Record {
    unit: usize,
    word_like: bool,
}

fn record(table: &str, ordinal: usize) -> Option<Record> {
    let raw =
        table.get(ordinal.checked_mul(RECORD)?..ordinal.checked_add(1)?.checked_mul(RECORD)?)?;
    Some(Record {
        unit: usize::from_str_radix(raw.get(0..8)?, 16).ok()?,
        word_like: raw.get(8..9)? == "1",
    })
}

/// The state shared by `containing` and the iterator: the %Segments% cell,
/// its string value and its granularity.
struct Segments<'gc> {
    cell: Gc<'gc, JsCell>,
    string: Val<'gc>,
    word: bool,
}

fn segments_of<'gc>(
    vm: &mut Interp<'gc>,
    value: Val<'gc>,
    method: &str,
) -> Result<Segments<'gc>, Fail<'gc>> {
    let slots = require_slots(vm, value, SVC_SEGMENTS, method)?;
    let (Some(cell), Some(string)) = (value.cell(), home_of_target(vm, value)?) else {
        return Err(crate::exec::host("Segments object lost its string"));
    };
    Ok(Segments {
        cell,
        string,
        word: slot(&slots, "granularity") == "word",
    })
}

fn home_of_target<'gc>(
    vm: &mut Interp<'gc>,
    value: Val<'gc>,
) -> Result<Option<Val<'gc>>, Fail<'gc>> {
    let Some(cell) = value.cell() else {
        return Ok(None);
    };
    Ok(vm
        .scope
        .read_field(cell, |c| c.target())
        .map_err(fail_gc)?
        .map(Val::from_cell))
}

/// Spec: ECMA-402 §19.7.1 CreateSegmentDataObject for the segment with the
/// given ordinal; `None` past the last segment.
fn segment_data<'gc>(
    vm: &mut Interp<'gc>,
    segments: &Segments<'gc>,
    ordinal: usize,
) -> Result<Option<Val<'gc>>, Fail<'gc>> {
    let found = {
        let table = vm.scope.get(segments.cell).map_err(fail_gc)?.flags_str();
        record(table, ordinal)
            .map(|start| (record(table, ordinal + 1).map(|next| next.unit), start))
    };
    let Some((end, start)) = found else {
        return Ok(None);
    };
    // Extract the segment by UTF-16 code unit, so an unpaired surrogate is
    // still reported as itself (ECMA-402 §19.7.1).
    let units = vm.string_units(segments.string)?;
    let end = end.unwrap_or(units.len());
    let Some(segment) = units.get(start.unit..end) else {
        return Err(crate::exec::host("Segments boundary table is inconsistent"));
    };
    let segment = vm.new_string_units(segment)?;
    let object = vm.new_object()?;
    vm.create_data_str(object, "segment", segment)?;
    #[expect(
        clippy::cast_precision_loss,
        reason = "string offsets are far below 2^53"
    )]
    vm.create_data_str(object, "index", Val::number(start.unit as f64))?;
    vm.create_data_str(object, "input", segments.string)?;
    if segments.word {
        vm.create_data_str(object, "isWordLike", Val::bool(start.word_like))?;
    }
    Ok(Some(object))
}

/// Allocates a branded object below the intrinsic `proto_name`.
fn branded<'gc>(
    vm: &mut Interp<'gc>,
    callee: Val<'gc>,
    proto_name: &str,
    service: u32,
) -> Result<Val<'gc>, Fail<'gc>> {
    let proto = intrinsic(vm, callee, proto_name)?;
    let Some(proto_cell) = proto.cell() else {
        return Err(crate::exec::host("Segmenter intrinsic is missing"));
    };
    let cell = vm.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_INTL);
        cell.set_proto(token.field(proto_cell));
        cell.set_primitive_id(service);
        cell
    })?;
    Ok(Val::from_cell(cell))
}

pub(super) fn call<'gc>(
    vm: &mut Interp<'gc>,
    id: u32,
    c: &Call<'_, 'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    match id {
        // Spec: §19.1.1 Intl.Segmenter ( [ locales [ , options ] ] ).
        N_CTOR => {
            if !c.construct {
                return Err(vm.type_error("Intl.Segmenter constructor requires 'new'"));
            }
            let object = create_instance(vm, c, SVC_SEGMENTER, "Segmenter")?;
            let requested = canonicalize_locale_list(vm, c.arg(0))?;
            let options = get_options_object(vm, c.arg(1))?;
            get_locale_matcher(vm, options)?;
            let resolved = resolve_locale(&requested, &[], &[], &|_, _| Vec::new());
            let granularity = get_string_option(
                vm,
                options,
                "granularity",
                &["grapheme", "word", "sentence"],
            )?
            .unwrap_or_else(|| "grapheme".to_owned());
            let mut slots = Slots::new();
            slots.insert("locale".to_owned(), resolved.locale);
            slots.insert("dataLocale".to_owned(), resolved.data_locale);
            slots.insert("granularity".to_owned(), granularity);
            set_slots(vm, object, &slots)?;
            Ok(object)
        }
        N_SUPPORTED_LOCALES_OF => supported_locales_of(vm, c.arg(0), c.arg(1)),
        // Spec: §19.3.3 Intl.Segmenter.prototype.segment with §19.5.1
        // CreateSegmentsObject.
        N_SEGMENT => {
            let slots = require_slots(
                vm,
                c.this,
                SVC_SEGMENTER,
                "Intl.Segmenter.prototype.segment",
            )?;
            let units = vm.string_units(c.arg(0))?;
            let text = String::from_utf16_lossy(&units);
            let table = boundaries(
                slot(&slots, "dataLocale"),
                slot(&slots, "granularity"),
                &text,
            )
            .map_err(crate::exec::host)?;
            // Keep the original code units, unpaired surrogates included.
            let string = vm.new_string_units(&units)?;
            let segments = branded(vm, c.callee, SEGMENTS_PROTO, SVC_SEGMENTS)?;
            let (Some(cell), Some(string_cell)) = (segments.cell(), string.cell()) else {
                return Err(crate::exec::host("Segments allocation produced a non-cell"));
            };
            vm.scope
                .mutate_cell(cell, |cell, token| {
                    cell.set_target(token.field(string_cell));
                    cell.extra_mut().set_flags(table);
                })
                .map_err(fail_gc)?;
            let mut state = Slots::new();
            state.insert(
                "granularity".to_owned(),
                slot(&slots, "granularity").to_owned(),
            );
            set_slots(vm, segments, &state)?;
            Ok(segments)
        }
        // Spec: §19.3.4 Intl.Segmenter.prototype.resolvedOptions.
        N_RESOLVED_OPTIONS => {
            let slots = require_slots(
                vm,
                c.this,
                SVC_SEGMENTER,
                "Intl.Segmenter.prototype.resolvedOptions",
            )?;
            let object = vm.new_object()?;
            set_string(vm, object, "locale", slot(&slots, "locale"))?;
            set_string(vm, object, "granularity", slot(&slots, "granularity"))?;
            Ok(object)
        }
        // Spec: §19.5.2.1 %SegmentsPrototype%.containing ( index ).
        N_CONTAINING => {
            let segments = segments_of(vm, c.this, "%SegmentsPrototype%.containing")?;
            let index = vm.to_integer(c.arg(0))?;
            if index < 0.0 || !index.is_finite() {
                return Ok(Val::undef());
            }
            let ordinal = {
                let cell = vm.scope.get(segments.cell).map_err(fail_gc)?;
                let table = cell.flags_str();
                let count = table.len() / RECORD;
                // Binary search for the last segment starting at or before
                // `index`.
                let (mut low, mut high) = (0usize, count);
                while low < high {
                    let middle = low + (high - low) / 2;
                    #[expect(
                        clippy::cast_precision_loss,
                        reason = "string offsets are far below 2^53"
                    )]
                    let starts_after =
                        record(table, middle).is_none_or(|entry| entry.unit as f64 > index);
                    if starts_after {
                        high = middle;
                    } else {
                        low = middle + 1;
                    }
                }
                low.checked_sub(1)
            };
            let Some(ordinal) = ordinal else {
                return Ok(Val::undef());
            };
            // `index` at or past the string length is out of range.
            let length = {
                let Some(string_cell) = segments.string.cell() else {
                    return Err(crate::exec::host("Segments string is not a cell"));
                };
                vm.scope
                    .get(string_cell)
                    .map_err(fail_gc)?
                    .text()
                    .encode_utf16()
                    .count()
            };
            #[expect(
                clippy::cast_precision_loss,
                reason = "string offsets are far below 2^53"
            )]
            if index >= length as f64 {
                return Ok(Val::undef());
            }
            Ok(segment_data(vm, &segments, ordinal)?.unwrap_or_else(Val::undef))
        }
        // Spec: §19.5.2.2 %SegmentsPrototype% [ %Symbol.iterator% ] ( ) with
        // §19.6.1 CreateSegmentIterator.
        N_ITERATOR => {
            segments_of(vm, c.this, "%SegmentsPrototype%[Symbol.iterator]")?;
            let iterator = branded(vm, c.callee, SEGMENT_ITERATOR_PROTO, SVC_SEGMENT_ITERATOR)?;
            super::set_home(vm, iterator, c.this)?;
            set_slots(vm, iterator, &Slots::new())?;
            Ok(iterator)
        }
        // Spec: §19.6.2.1 %SegmentIteratorPrototype%.next ( ).
        N_NEXT => {
            require_slots(
                vm,
                c.this,
                SVC_SEGMENT_ITERATOR,
                "%SegmentIteratorPrototype%.next",
            )?;
            let (Some(cell), Some(owner)) = (c.this.cell(), home_of(vm, c.this)?) else {
                return Err(crate::exec::host(
                    "Segment iterator lost its Segments object",
                ));
            };
            let segments = segments_of(vm, owner, "%SegmentIteratorPrototype%.next")?;
            let ordinal = vm.scope.get(cell).map_err(fail_gc)?.iter_index();
            match segment_data(vm, &segments, ordinal as usize)? {
                Some(data) => {
                    vm.scope
                        .mutate_cell(cell, |cell, _| {
                            cell.set_iter_index(ordinal.saturating_add(1))
                        })
                        .map_err(fail_gc)?;
                    vm.iter_result(data, false)
                }
                None => vm.iter_result(Val::undef(), true),
            }
        }
        _ => Err(crate::exec::host(format!(
            "unknown Intl.Segmenter native {id}"
        ))),
    }
}
