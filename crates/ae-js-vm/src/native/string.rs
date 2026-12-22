use super::*;

/// ECMA-262 B.2.3.1 `CreateHTML(value, tag, attribute, value)` — the shared
/// annexB HTML-wrapper operation: coerce the receiver, wrap it in the tag,
/// and embed the attribute with `"` escaped as `&quot;` when present.
pub(super) fn create_html<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    attr: Val<'gc>,
    tag: &str,
    attribute: Option<&str>,
) -> Result<Val<'gc>, Fail<'gc>> {
    if vm.is_nullish(this) {
        return Err(vm.type_error("String.prototype HTML methods require a coercible receiver"));
    }
    let text = vm.to_string(this)?;
    let open = if let Some(name) = attribute {
        let mut value = vm.to_string(attr)?;
        value = value.replace('"', "&quot;");
        format!("<{tag} {name}=\"{value}\">")
    } else {
        format!("<{tag}>")
    };
    let out = format!("{open}{text}</{tag}>");
    vm.new_string(&out)
}

pub(super) fn str_slice<'gc>(
    units: &[u16],
    start: Val<'gc>,
    end: Val<'gc>,
    has_end: bool,
    vm: &mut Interp<'gc>,
) -> Result<Vec<u16>, Fail<'gc>> {
    let len = u32::try_from(units.len()).unwrap_or(u32::MAX);
    let from_index = clamp_index(len, vm.to_integer(start)?);
    let to_index = if vm.is_undefined(end) || !has_end {
        len
    } else {
        clamp_index(len, vm.to_integer(end)?)
    };
    let from = value::u32_as_usize(from_index).min(units.len());
    let to = value::u32_as_usize(to_index.max(from_index)).min(units.len());
    Ok(units[from..to].to_vec())
}

pub(super) fn str_substring<'gc>(
    units: &[u16],
    start: Val<'gc>,
    end: Val<'gc>,
    vm: &mut Interp<'gc>,
) -> Result<Vec<u16>, Fail<'gc>> {
    let len = u32::try_from(units.len()).unwrap_or(u32::MAX);
    // `ToIntegerOrInfinity` clamps against the length — the modular `ToUint32`
    // conversion must not apply, or `Infinity` drops to zero and huge values
    // wrap (ECMA-262 §22.1.3.23).
    let clamp = |v: f64| -> u32 {
        let v = v.max(0.0).min(f64::from(len));
        if v.is_nan() { 0 } else { v as u32 }
    };
    let mut from = clamp(vm.to_integer(start)?);
    let mut to = if vm.is_undefined(end) {
        len
    } else {
        clamp(vm.to_integer(end)?)
    };
    if from > to {
        std::mem::swap(&mut from, &mut to);
    }
    let from = value::u32_as_usize(from).min(units.len());
    let to = value::u32_as_usize(to).min(units.len());
    Ok(units[from..to].to_vec())
}

pub(super) fn str_substr<'gc>(
    units: &[u16],
    start: Val<'gc>,
    len_val: Val<'gc>,
    has_len: bool,
    vm: &mut Interp<'gc>,
) -> Result<Vec<u16>, Fail<'gc>> {
    let len = u32::try_from(units.len()).unwrap_or(u32::MAX);
    let mut from = vm.to_integer(start)?;
    if from < 0.0 {
        from += f64::from(len);
    }
    if from < 0.0 {
        from = 0.0;
    }
    // The start clamps into range rather than wrapping — a modulo conversion
    // would send Infinity to zero and restart the slice at the beginning
    // (ECMA-262 §B.2.3 steps 4–6 clamp ToInteger results directly).
    let from = if from.is_nan() {
        0
    } else if from >= f64::from(len) {
        len
    } else {
        from as u32
    };
    // The length is an unbounded integer clamped against the string — *not*
    // the modular `ToUint32` conversion, which would drop `Infinity` to zero
    // and wrap large values (ECMA-262 §B.2.3.1).
    // An explicitly-undefined length behaves exactly like an absent one —
    // the size runs to the string end (ECMA-262 §B.2.3 step 7 maps
    // undefined to +Infinity before clamping).
    let size = if has_len && !vm.is_undefined(len_val) {
        vm.to_integer(len_val)?.max(0.0)
    } else {
        f64::from(len)
    };
    let end = (f64::from(from) + size).min(f64::from(len));
    let end = if end < 0.0 { 0 } else { end as u32 };
    let from = value::u32_as_usize(from).min(units.len());
    let end = value::u32_as_usize(end).min(units.len());
    Ok(units.get(from..end).unwrap_or_default().to_vec())
}

/// Spec: ECMA-262 §22.1.3.5 — the receiver is coercible-checked and each
/// argument stringifies in order before concatenation.
pub(super) fn str_concat<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    args: &[Val<'gc>],
) -> Result<Val<'gc>, Fail<'gc>> {
    if vm.is_nullish(this) {
        return Err(vm.type_error("String.prototype.concat called on null or undefined"));
    }
    let mut units = vm.string_units(this)?;
    for item in args {
        units.extend_from_slice(&vm.string_units(*item)?);
    }
    vm.new_string_units(&units)
}

/// Spec: ECMA-262 §22.1.3.10 — search proceeds backwards from the clamped
/// position; a missing or non-finite position starts at the end.
pub(super) fn str_last_index<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    search: Val<'gc>,
    from: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    if vm.is_nullish(this) {
        return Err(vm.type_error("String.prototype.lastIndexOf called on null or undefined"));
    }
    let hay = vm.string_units(this)?;
    let needle = vm.string_units(search)?;
    let len = hay.len();
    let pos = if vm.is_undefined(from) {
        f64::INFINITY
    } else {
        vm.to_number(from)?
    };
    let start = if pos.is_nan() || pos == f64::INFINITY {
        len
    } else {
        let clamped = pos.max(0.0).min(len as f64) as usize;
        clamped.min(len)
    };
    if needle.len() > len {
        return Ok(Val::number(-1.0));
    }
    let limit = start.min(len - needle.len());
    let mut at = limit + 1;
    while at > 0 {
        at -= 1;
        if hay[at..].starts_with(&needle[..]) {
            return Ok(Val::number(at as f64));
        }
    }
    Ok(Val::number(-1.0))
}

pub(super) fn str_index<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    search: Val<'gc>,
    from: Val<'gc>,
    _includes: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    if vm.is_nullish(this) {
        return Err(vm.type_error("String.prototype method called on null or undefined"));
    }
    let hay = vm.string_units(this)?;
    let needle = vm.string_units(search)?;
    // ECMA-262 §22.1.3.9-10: the position is ToIntegerOrInfinity clamped
    // into 0..len — Infinity must saturate at the string end, not wrap
    // through the modular ToUint32 arithmetic that would read it as zero.
    let start = if vm.is_undefined(from) {
        0usize
    } else {
        let pos = vm.to_integer(from)?.max(0.0);
        if pos >= hay.len() as f64 {
            hay.len()
        } else {
            pos as usize
        }
    };
    let found = find_units(&hay, &needle, start);
    Ok(Val::number(found.map_or(-1.0, |index| {
        f64::from(u32::try_from(index).unwrap_or(u32::MAX))
    })))
}

pub(super) fn str_includes<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    search: Val<'gc>,
    from: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    if vm.is_nullish(this) {
        return Err(vm.type_error("String.prototype method called on null or undefined"));
    }
    if vm.is_regexp_spec(search)? {
        return Err(vm.type_error(
            "First argument to String.prototype.includes must not be a regular expression",
        ));
    }
    let index = str_index(vm, this, search, from, true)?;
    Ok(Val::bool(vm.as_number(index).is_some_and(|n| n >= 0.0)))
}

pub(super) fn str_split<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    sep: Val<'gc>,
    limit: Val<'gc>,
    has_limit: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    if vm.is_nullish(this) {
        return Err(vm.type_error("String.prototype method called on null or undefined"));
    }
    // ECMA-262 §22.1.3.21 step 3: object separators carrying a callable
    // `Symbol.split` decide the operation; the limit argument passes through
    // in the exact spec position, even when undefined.
    if vm.is_object(sep)? {
        let sym_key = crate::exec::PKey::Sym(SYM_SPLIT);
        let method = vm.get(sep, sym_key, sep)?;
        if !vm.is_undefined(method) && !vm.is_null(method) {
            if !vm.is_callable(method)? {
                return Err(vm.type_error("Symbol.split is not a function"));
            }
            let limit_arg = if has_limit { limit } else { Val::undef() };
            return vm.call_value(method, sep, &[this, limit_arg], CallMode::Call);
        }
    }
    let units = vm.string_units(this)?;
    let cap = if has_limit && !vm.is_undefined(limit) {
        value::to_uint32(vm.to_number(limit)?)
    } else {
        u32::MAX
    };
    let out = vm.new_array()?;
    if vm.is_undefined(sep) {
        if cap == 0 {
            return Ok(out);
        }
        let value = vm.new_string_units(&units)?;
        vm.create_data_index(out, 0, value)?;
        return Ok(out);
    }
    if vm.is_regexp_spec(sep)? {
        return split_regexp(vm, &units, sep, cap);
    }
    // ECMA-262 §22.1.3.21: the separator stringifies BEFORE the zero-limit
    // early return inside SplitString, so a throwing toString escapes even
    // when the limit is zero.
    let sep = vm.string_units(sep)?;
    if cap == 0 {
        return Ok(out);
    }
    if sep.is_empty() {
        let mut index = 0u32;
        for unit in units {
            if index >= cap {
                break;
            }
            let value = vm.new_string_units(&[unit])?;
            vm.create_data_index(out, index, value)?;
            index = index.saturating_add(1);
        }
        return Ok(out);
    }
    // `SplitString` scans for the separator in the subject's own code units;
    // splitting the display text would turn an unpaired surrogate into U+FFFD.
    let mut index = 0u32;
    let mut cursor = 0usize;
    loop {
        if index >= cap {
            break;
        }
        let found = find_units(&units, &sep, cursor);
        let end = found.unwrap_or(units.len());
        let value = vm.new_string_units(&units[cursor..end])?;
        vm.create_data_index(out, index, value)?;
        index = index.saturating_add(1);
        match found {
            Some(at) => cursor = at.saturating_add(sep.len()),
            None => break,
        }
    }
    Ok(out)
}

pub(super) fn str_replace<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    search: Val<'gc>,
    replace: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    if vm.is_nullish(this) {
        return Err(vm.type_error("String.prototype method called on null or undefined"));
    }
    // ECMA-262 §22.1.3.14 step 3: an object search value carrying a callable
    // `Symbol.replace` decides the whole operation — the string fast path
    // below only runs for patterns without the well-known method.
    if vm.is_object(search)? {
        let sym_key = crate::exec::PKey::Sym(SYM_REPLACE);
        let method = vm.get(search, sym_key, search)?;
        if !vm.is_undefined(method) && !vm.is_null(method) {
            if !vm.is_callable(method)? {
                return Err(vm.type_error("Symbol.replace is not a function"));
            }
            return vm.call_value(method, search, &[this, replace], CallMode::Call);
        }
    }
    let units = vm.string_units(this)?;
    // ECMA-262 §22.1.3.17 steps 4-6: the search string and a non-callable
    // replacement convert before the search runs — a poisoned toString
    // fires exactly once even when nothing matches. A regexp whose own
    // @@replace shadows the inherited protocol reaches this path and
    // stringifies like any other value.
    let needle_units = vm.string_units(search)?;
    let replace = if vm.is_callable(replace)? {
        replace
    } else {
        let converted = vm.string_units(replace)?;
        vm.new_string_units(&converted)?
    };
    let Some(pos) = find_units(&units, &needle_units, 0) else {
        return vm.new_string_units(&units);
    };
    let tail = pos.saturating_add(needle_units.len()).min(units.len());
    let matched = &units[pos..tail];
    let replacement = replacement(vm, replace, matched, &[], pos, &units)?;
    let mut out: Vec<u16> = Vec::new();
    out.extend_from_slice(&units[..pos]);
    out.extend_from_slice(&replacement);
    out.extend_from_slice(&units[tail..]);
    vm.new_string_units(&out)
}

/// Spec: ECMA-262 §22.1.3.19. `replaceAll` requires a global regular
/// expression when given one; string patterns replace every occurrence, each
/// passing through GetSubstitution so `$` patterns expand per match.
pub(super) fn str_replace_all<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    search: Val<'gc>,
    replace: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    if vm.is_nullish(this) {
        return Err(vm.type_error("String.prototype method called on null or undefined"));
    }
    // ECMA-262 §22.1.3.14 steps 2-3 ordering: every observable step on the
    // search value — IsRegExp, the flags read and validation, the @@replace
    // lookup — precedes the very first conversion of the receiver or the
    // replacement, so a poisoned toString never fires when the flags check
    // throws. The flags themselves pass RequireObjectCoercible before
    // ToString: null or undefined reject as TypeError rather than
    // stringifying into "null"/"undefined".
    // Only objects carry an observable protocol: primitive search values
    // skip IsRegExp, the flags read, and the @@replace lookup entirely, so
    // a Symbol.replace getter planted on a primitive prototype never fires.
    if vm.is_object(search)? {
        if vm.is_regexp_spec(search)? {
            let flags_val = vm.get_str(search, "flags")?;
            if vm.is_nullish(flags_val) {
                return Err(vm.type_error("replaceAll requires a global regular expression"));
            }
            let flags = vm.to_string(flags_val)?;
            if !flags.contains('g') {
                return Err(vm.type_error("replaceAll requires a global regular expression"));
            }
        }
        // Step 2.c-d: the @@replace method decides — inherited or own — and
        // only its absence falls through to the string-search path, where
        // the search value stringifies. An own undefined shadow therefore
        // disables the regexp protocol entirely.
        let sym = crate::exec::PKey::Sym(SYM_REPLACE);
        let replacer = vm.get(search, sym, search)?;
        if !vm.is_undefined(replacer) && !vm.is_null(replacer) {
            if !vm.is_callable(replacer)? {
                return Err(vm.type_error("Symbol.replace is not a function"));
            }
            return vm.call_value(replacer, search, &[this, replace], CallMode::Call);
        }
    }
    let units = vm.string_units(this)?;
    let needle_units = vm.string_units(search)?;
    // ECMA-262 §22.1.3.14 step 6: a non-callable replacement converts to a
    // string exactly once, before any match is found — repeating the
    // conversion per match would re-fire user toString observably.
    let replace = if vm.is_callable(replace)? {
        replace
    } else {
        {
            let converted = vm.string_units(replace)?;
            vm.new_string_units(&converted)?
        }
    };
    let mut out: Vec<u16> = Vec::new();
    if needle_units.is_empty() {
        // Empty needle inserts the replacement at every position boundary.
        let mut pos = 0usize;
        while pos <= units.len() {
            let replacement = replacement(vm, replace, &[], &[], pos, &units)?;
            out.extend_from_slice(&replacement);
            if pos < units.len() {
                out.push(units[pos]);
                pos += 1;
            } else {
                break;
            }
        }
        return vm.new_string_units(&out);
    }
    let mut cursor = 0usize;
    while let Some(pos) = find_units(&units, &needle_units, cursor) {
        let tail = pos.saturating_add(needle_units.len()).min(units.len());
        let replacement = replacement(vm, replace, &units[pos..tail], &[], pos, &units)?;
        out.extend_from_slice(&units[cursor..pos]);
        out.extend_from_slice(&replacement);
        cursor = tail;
    }
    out.extend_from_slice(&units[cursor..]);
    vm.new_string_units(&out)
}

/// Spec: ECMA-262 §22.1.3.16 — String.prototype.repeat. Negative and
/// infinite counts are RangeErrors; NaN and zero produce the empty string.
pub(super) fn str_repeat<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    count: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    if vm.is_nullish(this) {
        return Err(vm.type_error("String.prototype method called on null or undefined"));
    }
    let units = vm.string_units(this)?;
    let n = vm.to_integer(count)?;
    if n < 0.0 || n.is_infinite() {
        return Err(vm.range_error("repeat count must be a finite non-negative number"));
    }
    let n = n as usize;
    if n == 0 || units.is_empty() {
        return vm.new_string("");
    }
    let total = units.len().saturating_mul(n);
    if total > (1usize << 31) {
        return Err(vm.range_error("repeat count produces an oversized string"));
    }
    let mut out: Vec<u16> = Vec::with_capacity(total);
    for _ in 0..n {
        out.extend_from_slice(&units);
    }
    vm.new_string_units(&out)
}

/// Spec: ECMA-262 §22.1.3.5 — String.prototype.codePointAt. Surrogate pairs
/// combine; lone surrogates report their own unit value.
pub(super) fn str_code_point_at<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    pos: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    if vm.is_nullish(this) {
        return Err(vm.type_error("String.prototype method called on null or undefined"));
    }
    let units = vm.string_units(this)?;
    let pos = vm.to_integer(pos)?;
    if pos < 0.0 || pos >= units.len() as f64 {
        return Ok(Val::undef());
    }
    let at = pos as usize;
    let first = u32::from(units[at]);
    if (0xD800..0xDC00).contains(&first)
        && at + 1 < units.len()
        && (0xDC00..0xE000).contains(&u32::from(units[at + 1]))
    {
        let second = u32::from(units[at + 1]);
        let cp = 0x10000 + ((first - 0xD800) << 10) + (second - 0xDC00);
        return Ok(Val::number(f64::from(cp)));
    }
    Ok(Val::number(f64::from(first)))
}

// Spec: ECMA-262 §22.1.2.4 (`String.raw`). The cooked template object is only
// inspected through its `raw` member; segment count comes from the raw array's
// length, and substitution concatenation is bounded by both the segment count
// and the actual number of substitution arguments.
pub(super) fn str_raw<'gc>(vm: &mut Interp<'gc>, args: &[Val<'gc>]) -> Result<Val<'gc>, Fail<'gc>> {
    let template = args.first().copied().unwrap_or_else(Val::undef);
    let cooked = vm.to_object(template)?;
    let raw_val = vm.get(cooked, crate::exec::PKey::Str("raw".into()), cooked)?;
    let raw = vm.to_object(raw_val)?;
    let len_val = vm.get(raw, crate::exec::PKey::Str("length".into()), raw)?;
    let segments = vm.to_integer(len_val)?.max(0.0);
    if segments <= 0.0 {
        return vm.new_string("");
    }
    let mut out = String::new();
    let mut index = 0u32;
    loop {
        let seg_val = vm.get(raw, crate::exec::PKey::Index(index), raw)?;
        let seg = vm.to_string(seg_val)?;
        out.push_str(&seg);
        if u64::from(index) + 1 >= segments as u64 {
            break;
        }
        let sub_index = usize::try_from(index).map_err(|_| host("raw index overflow"))?;
        if sub_index + 1 < args.len() {
            let sub = vm.to_string(args[sub_index + 1])?;
            out.push_str(&sub);
        }
        index = index.saturating_add(1);
    }
    vm.new_string(&out)
}

/// Spec: ECMA-262 §22.1.3.10 — String.prototype.localeCompare.
///
/// Canonically equivalent strings compare equal (Unicode Standard §3.7), so
/// both operands are NFC-normalized before the ordering. The remaining order
/// stays code-unit order: this is a root-collation fallback, not a locale
/// tailor.
pub(super) fn str_locale_compare<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    that: Val<'gc>,
    locales: Val<'gc>,
    options: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    if vm.is_nullish(this) {
        return Err(vm.type_error("String.prototype method called on null or undefined"));
    }
    let a = vm.to_string(this)?;
    let b = vm.to_string(that)?;
    crate::intl::locale_compare(vm, &a, &b, locales, options)
}

/// Spec: ECMA-262 §22.1.3.15/16 — String.prototype.padStart/padEnd.
/// Conversion order is exact: receiver coercion, then the length, then the
/// fill string — a throwing fill `toString` must not fire before a throwing
/// length `valueOf` has had its chance to propagate. The result is assembled
/// from UTF-16 code units, so a padding string cut in the middle of a
/// surrogate pair keeps its lone code unit rather than a replacement scalar.
pub(super) fn str_pad<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    len: Val<'gc>,
    fill: Val<'gc>,
    start: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    if vm.is_nullish(this) {
        return Err(vm.type_error("String.prototype method called on null or undefined"));
    }
    let units = vm.string_units(this)?;
    let max_len = vm.to_integer(len)?.clamp(0.0, 9_007_199_254_740_991.0);
    let fill_units = if vm.is_undefined(fill) {
        vec![u16::from(b' ')]
    } else {
        vm.string_units(fill)?
    };
    let len_now = units.len() as f64;
    if max_len <= len_now || fill_units.is_empty() {
        return vm.new_string_units(&units);
    }
    let pad_len = (max_len - len_now) as usize;
    let mut pad: Vec<u16> = Vec::with_capacity(pad_len);
    while pad.len() < pad_len {
        let take = (pad_len - pad.len()).min(fill_units.len());
        pad.extend_from_slice(&fill_units[..take]);
    }
    let padded: Vec<u16> = if start {
        pad.iter().chain(units.iter()).copied().collect()
    } else {
        units.iter().chain(pad.iter()).copied().collect()
    };
    vm.new_string_units(&padded)
}

/// `String.prototype[Symbol.iterator]` (ECMA-262 §22.1.3.36): the receiver is
/// coerced with RequireObjectCoercible + ToString before the iterator exists,
/// so a throwing `toString` propagates instead of being boxed away.
pub(super) fn str_iterator<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    if vm.is_nullish(this) {
        return Err(vm.type_error("String.prototype method called on null or undefined"));
    }
    let units = vm.string_units(this)?;
    let text = vm.new_string_units(&units)?;
    vm.make_iterator(text)
}

pub(super) fn str_edge<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    search: Val<'gc>,
    from: Val<'gc>,
    start: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    if vm.is_nullish(this) {
        return Err(vm.type_error("String.prototype method called on null or undefined"));
    }
    if vm.is_regexp_spec(search)? {
        return Err(vm.type_error("First argument must not be a regular expression"));
    }
    let hay = vm.string_units(this)?;
    let needle = vm.string_units(search)?;
    let len = hay.len();
    let pos = if vm.is_undefined(from) {
        if start { 0 } else { len }
    } else {
        let n = vm.to_integer(from)?;
        if n < 0.0 {
            0
        } else {
            value::u32_as_usize(value::to_uint32(n).min(u32::try_from(len).unwrap_or(u32::MAX)))
        }
    };
    let ok = if start {
        hay.get(pos..).is_some_and(|tail| tail.starts_with(&needle))
    } else {
        let end = pos.min(len);
        end >= needle.len() && hay.get(end - needle.len()..end) == Some(needle.as_slice())
    };
    Ok(Val::bool(ok))
}

/// `String.fromCodePoint` (ECMA-262 §22.1.2.2). Each argument coerces with
/// `ToNumber` and must be an integer in the Unicode scalar range `0..=0x10FFFF`;
/// astral code points encode as surrogate pairs. Out-of-range values are a
/// `RangeError`.
pub(super) fn str_from_code_point<'gc>(
    vm: &mut Interp<'gc>,
    args: &[Val<'gc>],
) -> Result<Val<'gc>, Fail<'gc>> {
    let mut units = Vec::new();
    for arg in args {
        let n = vm.to_number(*arg)?;
        if n.fract() != 0.0 || !(0.0..=1_114_111.0).contains(&n) {
            return Err(vm.range_error("code point out of range"));
        }
        let cp = n as u32;
        if cp < 0x10000 {
            units.push(cp as u16);
        } else {
            let rest = cp - 0x10000;
            units.push(0xD800 | ((rest >> 10) as u16));
            units.push(0xDC00 | ((rest & 0x3FF) as u16));
        }
    }
    vm.new_string_units(&units)
}

/// `String.fromCharCode` (ECMA-262 §22.1.2.1). Each argument truncates to a
/// 16-bit code unit — no range validation, values wrap modulo 2^16.
pub(super) fn str_from_char_code<'gc>(
    vm: &mut Interp<'gc>,
    args: &[Val<'gc>],
) -> Result<Val<'gc>, Fail<'gc>> {
    let mut units = Vec::new();
    for arg in args {
        let n = vm.to_number(*arg)?;
        units.push(value::to_uint32(n) as u16);
    }
    vm.new_string_units(&units)
}

fn find_units(hay: &[u16], needle: &[u16], start: usize) -> Option<usize> {
    if needle.is_empty() {
        return Some(start.min(hay.len()));
    }
    hay.get(start..)?
        .windows(needle.len())
        .position(|window| window == needle)
        .map(|index| index + start)
}

pub(super) fn trim_es(text: &str) -> &str {
    text.trim_matches(is_es_space)
}

pub(super) fn is_es_space(ch: char) -> bool {
    matches!(
        ch,
        '\u{0009}'
            | '\u{000A}'
            | '\u{000B}'
            | '\u{000C}'
            | '\u{000D}'
            | '\u{0020}'
            | '\u{00A0}'
            | '\u{1680}'
            | '\u{2000}'
            ..='\u{200A}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202F}'
                | '\u{205F}'
                | '\u{3000}'
                | '\u{FEFF}'
    )
}

pub(super) fn replacement<'gc>(
    vm: &mut Interp<'gc>,
    replace: Val<'gc>,
    matched: &[u16],
    groups: &[Option<Vec<u16>>],
    pos: usize,
    whole: &[u16],
) -> Result<Vec<u16>, Fail<'gc>> {
    if vm.is_callable(replace)? {
        let mut args = vec![vm.new_string_units(matched)?];
        for group in groups {
            args.push(match group {
                Some(text) => vm.new_string_units(text)?,
                None => Val::undef(),
            });
        }
        args.push(Val::number(f64::from(
            u32::try_from(pos).unwrap_or(u32::MAX),
        )));
        args.push(vm.new_string_units(whole)?);
        let called = vm.call_value(replace, Val::undef(), &args, CallMode::Call)?;
        return vm.string_units(called);
    }
    let raw = vm.string_units(replace)?;
    // The string-pattern paths carry no captures, so the substitution is
    // always nameless — the shared GetSubstitution implementation applies
    // the same capture-index, literal-scanning, and `$'`/`` $` `` semantics
    // the regexp paths use.
    vm.get_substitution(matched, whole, pos, groups, &raw, None)
}

fn split_regexp<'gc>(
    vm: &mut Interp<'gc>,
    units: &[u16],
    regexp: Val<'gc>,
    cap: u32,
) -> Result<Val<'gc>, Fail<'gc>> {
    let out = vm.new_array()?;
    let mut last = 0usize;
    let mut index = 0u32;
    let mut cursor = 0usize;
    while index < cap {
        let Some(found) = vm.regexp_exec_at(regexp, units, cursor, true)? else {
            break;
        };
        if found.end == last && found.end == cursor && cursor != 0 && found.start == found.end {
            cursor = cursor.saturating_add(1);
            continue;
        }
        if found.start == units.len() && found.start == found.end && cursor >= units.len() {
            break;
        }
        let from = last.min(units.len());
        let to = found.start.clamp(from, units.len());
        let value = vm.new_string_units(&units[from..to])?;
        vm.create_data_index(out, index, value)?;
        index = index.saturating_add(1);
        last = found.end;
        cursor = if found.end == found.start {
            found.end.saturating_add(1)
        } else {
            found.end
        };
        if cursor > units.len() || index >= cap {
            break;
        }
    }
    if index < cap {
        let from = last.min(units.len());
        let value = vm.new_string_units(&units[from..])?;
        vm.create_data_index(out, index, value)?;
    }
    Ok(out)
}
