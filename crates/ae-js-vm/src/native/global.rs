use super::*;

/// `new Proxy(target, handler)` (ECMA-262 §28.2.1.1): both arguments must be
/// objects, and the constructor is invalid without `new`. The proxy cell
/// captures both references; revocation severs them in place.
pub(super) fn proxy_ctor<'gc>(
    vm: &mut Interp<'gc>,
    target: Val<'gc>,
    handler: Val<'gc>,
    construct: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    if !construct {
        return Err(vm.type_error("Proxy constructor requires 'new'"));
    }
    vm.new_proxy(target, handler)
}

/// `Proxy.revocable(target, handler)` (ECMA-262 §28.2.2.1): creates a proxy
/// paired with a revoke closure that severs the target/handler link when
/// called. The closure carries the proxy in its `target` edge.
pub(super) fn proxy_revocable<'gc>(
    vm: &mut Interp<'gc>,
    target: Val<'gc>,
    handler: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    vm.proxy_revocable_impl(target, handler)
}

pub(super) fn string_ctor<'gc>(
    vm: &mut Interp<'gc>,
    value: Val<'gc>,
    missing: bool,
    construct: bool,
    new_target: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    // Spec: ECMA-262 §22.1.1.1. Only the `String` conversion function may
    // stringify a primitive Symbol; implicit `ToString` still throws.
    let text = if missing {
        String::new()
    } else if !construct && vm.symbol_id(value).is_some() {
        let id = vm.symbol_id(value).unwrap_or(0);
        format!("Symbol({})", vm.symbol_description(id).unwrap_or_default())
    } else {
        vm.to_string(value)?
    };
    if construct {
        let obj = vm.new_string_box(&text)?;
        apply_new_target(vm, obj, new_target)
    } else {
        vm.new_string(&text)
    }
}

/// `FromPropertyDescriptor` (ECMA-262 §6.2.6.4).
pub(super) fn descriptor_object<'gc>(
    vm: &mut Interp<'gc>,
    desc: crate::exec::OwnProperty<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let out = vm.new_object()?;
    if desc.accessor {
        vm.create_data_str(out, "get", desc.getter.unwrap_or_else(Val::undef))?;
        vm.create_data_str(out, "set", desc.setter.unwrap_or_else(Val::undef))?;
    } else {
        vm.create_data_str(out, "value", desc.value)?;
        vm.create_data_str(out, "writable", Val::bool(desc.writable))?;
    }
    vm.create_data_str(out, "enumerable", Val::bool(desc.enumerable))?;
    vm.create_data_str(out, "configurable", Val::bool(desc.configurable))?;
    Ok(out)
}

pub(super) fn get_proto_builtin<'gc>(
    vm: &mut Interp<'gc>,
    obj: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let obj = vm.to_object(obj)?;
    vm.get_prototype(obj)
}

pub(super) fn define_property<'gc>(
    vm: &mut Interp<'gc>,
    obj: Val<'gc>,
    key: Val<'gc>,
    desc: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    if !vm.is_object(obj)? || !vm.is_object(desc)? {
        return Err(vm.type_error("Object.defineProperty expects objects"));
    }
    vm.define_property(obj, key, desc)?;
    Ok(obj)
}

pub(super) fn prevent<'gc>(vm: &mut Interp<'gc>, obj: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    // Spec: ECMA-262 §20.1.2.20. Primitives return unchanged; a false
    // [[PreventExtensions]] result is a TypeError here rather than a Boolean.
    if !vm.is_object(obj)? {
        return Ok(obj);
    }
    if !vm.prevent_extensions(obj)? {
        return Err(vm.type_error("Cannot prevent extensions"));
    }
    Ok(obj)
}

pub(super) fn is_extensible<'gc>(
    vm: &mut Interp<'gc>,
    obj: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    if !vm.is_object(obj)? {
        return Ok(Val::bool(false));
    }
    Ok(Val::bool(vm.extensible(obj)?))
}

/// Whether `text` is a `PropertyName` the NativeFunction grammar accepts:
/// an ASCII `IdentifierName`, or a computed `[ ... ]` name as the test262
/// matcher handles it. Built-in names are ASCII, so a wider Unicode check is
/// unnecessary; anything else falls back to an anonymous form, which the
/// grammar always allows.
pub(super) fn native_name_ok(text: &str) -> bool {
    if let Some(inner) = text.strip_prefix('[') {
        let Some(name) = inner.strip_suffix(']') else {
            return false;
        };
        return !name.contains(']');
    }
    let mut chars = text.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_' || first == '$')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
}

pub(super) enum ArrayScan {
    Find,
    FindIndex,
    Some,
    Every,
}

/// ArrayCreate length for the change-array-by-copy methods: ToLength, then
/// the 2^32-1 array-index ceiling.
pub(super) fn checked_array_len<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
) -> Result<u32, Fail<'gc>> {
    let n = vm.length_of(this)?;
    let n = if n.is_nan() || n <= 0.0 {
        0.0
    } else {
        n.min(9_007_199_254_740_991.0).trunc()
    };
    if n > 4_294_967_295.0 {
        return Err(vm.range_error("Invalid array length"));
    }
    Ok(n as u32)
}

pub(super) fn u32_len(n: f64) -> u32 {
    if n.is_nan() || n <= 0.0 {
        return 0;
    }
    if !n.is_finite() || n >= f64::from(u32::MAX) {
        return u32::MAX;
    }
    n.trunc() as u32
}

/// Reads every index in `0..len` through the prototype chain — the copying
/// semantics shared by the immutable array methods, whose outputs are dense
/// even where the input has holes (ECMA-262 §23.1.3.34-38).
pub(super) fn dense_copy<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    len: u32,
) -> Result<Val<'gc>, Fail<'gc>> {
    vm.with_native_roots(|vm| {
        let this = vm.root_native(this);
        let out = vm.new_array()?;
        let out = vm.root_native(out);
        let mut index = 0u32;
        while index < len {
            vm.safepoint_poll()?;
            let value = vm.get_index(this.get(vm), index)?;
            vm.create_data_index(out.get(vm), index, value)?;
            index = index.saturating_add(1);
        }
        vm.set_length(out.get(vm), f64::from(len))?;
        Ok(out.get(vm))
    })
}

// ---------------------------------------------------------------------------
// Date (ECMA-262 §21.4)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
pub(super) enum DatePart {
    Time,
    Year,
    Month,
    Date,
    Day,
    Hours,
    Minutes,
    Seconds,
    Ms,
}

pub(super) fn pad2(n: f64) -> String {
    format!("{:02}", n as i64)
}

pub(super) fn pad3(n: f64) -> String {
    format!("{:03}", n as i64)
}

pub(super) fn year_str(y: f64) -> String {
    if (0.0..=9999.0).contains(&y) {
        format!("{:04}", y as i64)
    } else if y < 0.0 {
        // Negative years carry the sign ahead of at least four digits —
        // the six-digit padding applies only to positive extended years
        // (ECMA-262 §21.4.4.41 YearString).
        format!("-{:04}", y.abs() as i64)
    } else {
        format!("+{:06}", y as i64)
    }
}

pub(super) type TakeNumFn<'a> = &'a dyn Fn(&[u8], &mut usize, usize) -> Option<f64>;

pub(super) type ExpectFn<'a> = &'a dyn Fn(&[u8], &mut usize, u8) -> bool;

pub(super) fn make_iterator<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let obj = vm.to_object(this)?;
    vm.make_iterator(obj)
}

/// `Array.prototype.keys` (ECMA-262 §23.1.5.1). Holes yield their indices;
/// the iterator is live against the target array.
pub(super) fn make_iterator_keys<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let obj = vm.to_object(this)?;
    vm.make_iterator_mode(obj, 8)
}

/// `Array.prototype.entries` (ECMA-262 §23.1.5.3). Yields `[index, value]`
/// pairs, with holes reading as `undefined` values.
pub(super) fn make_iterator_entries<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let obj = vm.to_object(this)?;
    vm.make_iterator_mode(obj, 9)
}

pub(super) fn iter_next<'gc>(vm: &mut Interp<'gc>, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    vm.iterator_next(this)
}

pub(super) fn char_code_at<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    index: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    if vm.is_nullish(this) {
        return Err(vm.type_error("String.prototype method called on null or undefined"));
    }
    let n = vm.to_integer(index)?;
    if n < 0.0 {
        return Ok(Val::number(f64::NAN));
    }
    let i = value::u32_as_usize(value::to_uint32(n));
    let unit = vm.with_string_units(this, |units| units.get(i).copied())?;
    match unit {
        Some(unit) => Ok(Val::number(f64::from(u32::from(unit)))),
        None => Ok(Val::number(f64::NAN)),
    }
}

pub(super) fn encode<'gc>(
    vm: &mut Interp<'gc>,
    units: &[u16],
    component: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    match percent_encode(units, component) {
        Ok(units) => vm.new_string_units(&units),
        Err(message) => Err(vm.uri_error(message)),
    }
}

pub(super) fn decode<'gc>(
    vm: &mut Interp<'gc>,
    units: &[u16],
    component: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    match percent_decode(units, component) {
        Ok(units) => vm.new_string_units(&units),
        Err(message) => Err(vm.uri_error(message)),
    }
}

pub(super) fn parse_int<'gc>(
    text: &str,
    radix_val: Val<'gc>,
    vm: &mut Interp<'gc>,
) -> Result<f64, Fail<'gc>> {
    let text = text.trim_matches(is_es_space);
    let mut chars = text.chars().peekable();
    let mut sign = 1.0;
    match chars.peek().copied() {
        Some('+') => {
            chars.next();
        }
        Some('-') => {
            sign = -1.0;
            chars.next();
        }
        _ => {}
    }
    let radix = if vm.is_undefined(radix_val) {
        0
    } else {
        value::to_uint32(vm.to_number(radix_val)?)
    };
    if radix == 1 || radix > 36 {
        return Ok(f64::NAN);
    }
    let body: String = chars.collect();
    let hex = body.len() >= 2 && (body.starts_with("0x") || body.starts_with("0X"));
    let (digits, radix) = if radix == 0 {
        if hex {
            (&body[2..], 16)
        } else {
            (body.as_str(), 10)
        }
    } else if radix == 16 && hex {
        (&body[2..], 16)
    } else {
        (body.as_str(), radix)
    };
    let mut value = 0.0_f64;
    let mut any = false;
    for ch in digits.chars() {
        let digit = ch.to_digit(radix).ok_or(0);
        let Ok(digit) = digit else { break };
        any = true;
        value = value.mul_add(f64::from(radix), f64::from(digit));
    }
    if !any { Ok(f64::NAN) } else { Ok(sign * value) }
}

pub(super) fn parse_float_js(text: &str) -> f64 {
    let text = text.trim_matches(is_es_space);
    if text.is_empty() {
        return f64::NAN;
    }
    let bytes = text.as_bytes();
    let mut end = 0;
    if bytes.first() == Some(&b'+') || bytes.first() == Some(&b'-') {
        end = 1;
    }
    if text[end..].starts_with("Infinity") {
        return if bytes.first() == Some(&b'-') {
            f64::NEG_INFINITY
        } else {
            f64::INFINITY
        };
    }
    let bytes_rest = &text.as_bytes()[end..];
    let mut cursor = 0usize;
    let mut mantissa_end = 0usize;
    let mut saw_digit = false;
    let mut saw_dot = false;
    // Mantissa: digits with at most one dot — the longest valid prefix.
    while let Some(&byte) = bytes_rest.get(cursor) {
        match byte {
            b'0'..=b'9' => {
                saw_digit = true;
                cursor += 1;
                mantissa_end = cursor;
            }
            b'.' if !saw_dot => {
                saw_dot = true;
                cursor += 1;
                // A trailing dot only counts when digits precede it; either
                // way the mantissa end stays at the last digit.
                if saw_digit {
                    mantissa_end = cursor;
                }
            }
            _ => break,
        }
    }
    if !saw_digit {
        return f64::NAN;
    }
    // Exponent: `e`/`E` with an optional sign participates only when at least
    // one digit follows — otherwise the literal ends at the mantissa.
    let mut full_end = mantissa_end;
    if matches!(bytes_rest.get(cursor), Some(b'e' | b'E')) {
        let mut exp_cursor = cursor + 1;
        if matches!(bytes_rest.get(exp_cursor), Some(b'+' | b'-')) {
            exp_cursor += 1;
        }
        let digits_start = exp_cursor;
        while matches!(bytes_rest.get(exp_cursor), Some(b'0'..=b'9')) {
            exp_cursor += 1;
        }
        if exp_cursor > digits_start {
            full_end = exp_cursor;
        }
    }
    text[..end + full_end].parse().unwrap_or(f64::NAN)
}

/// `escape` (Annex B.2.1.1): the unescaped set passes through, everything below
/// 256 becomes `%XX`, and every other code unit — surrogate pairs included —
/// becomes `%uXXXX`. The result is ASCII.
pub(super) fn escape_units(units: &[u16]) -> Vec<u16> {
    let mut out = Vec::with_capacity(units.len());
    for &unit in units {
        if matches!(
            unit,
            0x41..=0x5A | 0x61..=0x7A | 0x30..=0x39 | 0x40 | 0x2A | 0x5F | 0x2B | 0x2D | 0x2E | 0x2F
        ) {
            out.push(unit);
        } else if unit < 256 {
            out.push(u16::from(b'%'));
            out.push(hex(u32::from(unit) >> 4));
            out.push(hex(u32::from(unit) & 0xf));
        } else {
            out.push(u16::from(b'%'));
            out.push(u16::from(b'u'));
            out.push(hex(u32::from(unit) >> 12));
            out.push(hex((u32::from(unit) >> 8) & 0xf));
            out.push(hex((u32::from(unit) >> 4) & 0xf));
            out.push(hex(u32::from(unit) & 0xf));
        }
    }
    out
}

/// `unescape` (Annex B.2.1.2). `%uXXXX` yields that code unit — an unpaired
/// surrogate included — and `%XX` yields that code unit; anything else,
/// including an incomplete or non-hexadecimal escape, is copied verbatim.
pub(super) fn unescape_units(units: &[u16]) -> Vec<u16> {
    let mut out = Vec::with_capacity(units.len());
    let mut index = 0;
    while let Some(&unit) = units.get(index) {
        if unit == u16::from(b'%') {
            if units.get(index + 1) == Some(&u16::from(b'u'))
                && let Some(unit) = hex4_units(units, index + 2)
            {
                out.push(unit);
                index += 6;
                continue;
            }
            if let Some(byte) = hex2_units(units, index + 1) {
                out.push(u16::from(byte));
                index += 3;
                continue;
            }
        }
        out.push(unit);
        index += 1;
    }
    out
}

/// `Encode` (ECMA-262 §19.2.6.1.2): the unescaped set passes through, and every
/// other code point is percent-encoded as its UTF-8 octets. A leading surrogate
/// must be followed by a trailing one, and a lone trailing surrogate has no
/// encoding at all — both raise `URIError`.
fn percent_encode(units: &[u16], component: bool) -> Result<Vec<u16>, &'static str> {
    let mut out = Vec::with_capacity(units.len());
    let mut index = 0;
    while let Some(&unit) = units.get(index) {
        index += 1;
        if uri_unescaped(unit, component) {
            out.push(unit);
            continue;
        }
        let code_point = match unit {
            0xD800..=0xDBFF => {
                let low = units.get(index).copied().ok_or("URI malformed")?;
                if !(0xDC00..=0xDFFF).contains(&low) {
                    return Err("URI malformed");
                }
                index += 1;
                let high = u32::from(unit - 0xD800);
                let low = u32::from(low - 0xDC00);
                0x1_0000 + (high << 10) + low
            }
            0xDC00..=0xDFFF => return Err("URI malformed"),
            _ => u32::from(unit),
        };
        // A surrogate-free code point always exists for a unit or a valid pair.
        let scalar = char::from_u32(code_point).ok_or("URI malformed")?;
        let mut buf = [0u8; 4];
        for &octet in scalar.encode_utf8(&mut buf).as_bytes() {
            out.push(u16::from(b'%'));
            out.push(hex(u32::from(octet) >> 4));
            out.push(hex(u32::from(octet) & 0xf));
        }
    }
    Ok(out)
}

/// `Decode` (ECMA-262 §19.2.6.1.3): a run of `%XX` escapes gathers into UTF-8
/// octets and decodes back to code points, while every other code unit — an
/// unpaired surrogate included — passes through unchanged. A `%XX` that names a
/// reserved character ends the run under `decodeURI`, so that character keeps
/// its escaped spelling.
fn percent_decode(units: &[u16], component: bool) -> Result<Vec<u16>, &'static str> {
    let mut out = Vec::with_capacity(units.len());
    let mut octets = Vec::new();
    let mut index = 0;
    while let Some(&unit) = units.get(index) {
        if unit != u16::from(b'%') {
            out.push(unit);
            index += 1;
            continue;
        }
        let start = index;
        while units.get(index) == Some(&u16::from(b'%')) {
            let octet = percent_octet(units, index)?;
            if !component && uri_reserved(octet) {
                break;
            }
            octets.push(octet);
            index += 3;
        }
        if octets.is_empty() {
            // The run opened with a reserved character that stays escaped.
            let escape = units.get(start..start + 3).ok_or("URI malformed")?;
            out.extend_from_slice(escape);
            index = start + 3;
            continue;
        }
        let text = std::str::from_utf8(&octets).map_err(|_| "URI malformed")?;
        out.extend(text.encode_utf16());
        octets.clear();
    }
    Ok(out)
}

/// The octet a `%XX` escape at `index` names, or `URIError` when either unit is
/// missing or is not a hexadecimal digit.
fn percent_octet(units: &[u16], index: usize) -> Result<u8, &'static str> {
    let high = hex_unit(units, index + 1).ok_or("URI malformed")?;
    let low = hex_unit(units, index + 2).ok_or("URI malformed")?;
    Ok((high << 4) | low)
}

fn uri_reserved(byte: u8) -> bool {
    matches!(
        byte,
        b';' | b'/' | b'?' | b':' | b'@' | b'&' | b'=' | b'+' | b'$' | b',' | b'#'
    )
}

fn uri_unescaped(unit: u16, component: bool) -> bool {
    // Both unescaped sets are ASCII, so a non-ASCII unit is always escaped.
    let Ok(byte) = u8::try_from(unit) else {
        return false;
    };
    if byte.is_ascii_alphanumeric()
        || matches!(
            byte,
            b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')'
        )
    {
        return true;
    }
    !component
        && matches!(
            byte,
            b';' | b'/' | b'?' | b':' | b'@' | b'&' | b'=' | b'+' | b'$' | b',' | b'#'
        )
}

pub(super) fn hex(n: u32) -> u16 {
    const DIGITS: [u8; 16] = *b"0123456789ABCDEF";
    let index = usize::from(u8::try_from(n & 0xf).unwrap_or(0));
    u16::from(DIGITS.get(index).copied().unwrap_or(b'0'))
}

fn hex_val(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// A hexadecimal digit's value from one code unit. A unit above ASCII — even
/// one that a byte cast would wrap onto a digit — is not a digit.
fn hex_unit(units: &[u16], index: usize) -> Option<u8> {
    u8::try_from(*units.get(index)?).ok().and_then(hex_val)
}

fn hex2_units(units: &[u16], index: usize) -> Option<u8> {
    Some((hex_unit(units, index)? << 4) | hex_unit(units, index + 1)?)
}

fn hex4_units(units: &[u16], index: usize) -> Option<u16> {
    let a = u16::from(hex_unit(units, index)?);
    let b = u16::from(hex_unit(units, index + 1)?);
    let c = u16::from(hex_unit(units, index + 2)?);
    let d = u16::from(hex_unit(units, index + 3)?);
    Some((a << 12) | (b << 8) | (c << 4) | d)
}

pub(super) fn hex4(bytes: &[u8], index: usize) -> Option<u32> {
    let a = u32::from(hex_val(*bytes.get(index)?)?);
    let b = u32::from(hex_val(*bytes.get(index + 1)?)?);
    let c = u32::from(hex_val(*bytes.get(index + 2)?)?);
    let d = u32::from(hex_val(*bytes.get(index + 3)?)?);
    Some((a << 12) | (b << 8) | (c << 4) | d)
}

#[cfg(test)]
mod uri_codec_tests {
    use super::{percent_decode, percent_encode, unescape_units};

    const LONE_HIGH: u16 = 0xD800;
    const LONE_LOW: u16 = 0xDC00;

    fn units(text: &str) -> Vec<u16> {
        text.encode_utf16().collect()
    }

    #[test]
    fn decode_passes_unpaired_surrogates_through() {
        assert_eq!(percent_decode(&[LONE_HIGH], false), Ok(vec![LONE_HIGH]));
        assert_eq!(percent_decode(&[LONE_LOW], true), Ok(vec![LONE_LOW]));
        // Escapes on either side decode without disturbing the surrogate;
        // the input below spells `%41`, U+D800, `%42` in code units.
        let input = [0x25, 0x34, 0x31, LONE_HIGH, 0x25, 0x34, 0x32];
        assert_eq!(
            percent_decode(&input, false),
            Ok(vec![0x41, LONE_HIGH, 0x42])
        );
    }

    #[test]
    fn encode_rejects_unpaired_surrogates() {
        assert!(percent_encode(&[LONE_HIGH], false).is_err());
        assert!(percent_encode(&[LONE_LOW], false).is_err());
        assert!(percent_encode(&[LONE_HIGH, 0x41], true).is_err());
        assert!(percent_encode(&[0x41, LONE_LOW], true).is_err());
    }

    #[test]
    fn astral_code_points_round_trip() {
        let emoji = [0xD83D, 0xDE00];
        assert_eq!(percent_encode(&emoji, true), Ok(units("%F0%9F%98%80")));
        assert_eq!(
            percent_decode(&units("%F0%9F%98%80"), true),
            Ok(emoji.to_vec())
        );
        // Every astral code point is escaped, since none is in an unescaped set.
        let astral = [0xD801, 0xDC01];
        assert_eq!(percent_encode(&astral, false), Ok(units("%F0%90%90%81")));
        assert_eq!(
            percent_decode(&units("%F0%90%90%81"), false),
            Ok(astral.to_vec())
        );
    }

    #[test]
    fn malformed_escapes_are_uri_errors() {
        for malformed in ["%", "%4", "%G0", "%4G", "%C3", "%E0%80%80", "%ED%A0%80"] {
            assert!(
                percent_decode(&units(malformed), true).is_err(),
                "{malformed} must not decode"
            );
        }
        // A non-ASCII unit is not a hexadecimal digit even though a byte cast
        // would make its low byte one.
        assert!(percent_decode(&units("%\u{0141}1"), true).is_err());
    }

    #[test]
    fn decode_uri_keeps_reserved_characters_escaped() {
        assert_eq!(percent_decode(&units("%3B"), false), Ok(units("%3B")));
        assert_eq!(percent_decode(&units("%3b"), false), Ok(units("%3b")));
        assert_eq!(percent_decode(&units("%3B"), true), Ok(units(";")));
        // A reserved escape in the middle of a run ends it and survives.
        assert_eq!(
            percent_decode(&units("%41%3B%42"), false),
            Ok(units("A%3BB"))
        );
    }

    #[test]
    fn unescape_yields_surrogate_code_units() {
        assert_eq!(unescape_units(&units("%uD800")), vec![LONE_HIGH]);
        assert_eq!(unescape_units(&units("%udc00")), vec![LONE_LOW]);
        assert_eq!(unescape_units(&units("%41%u0042%C3")), units("AB\u{C3}"));
        // An incomplete or non-hexadecimal escape is copied verbatim.
        assert_eq!(unescape_units(&units("%u00")), units("%u00"));
        assert_eq!(unescape_units(&units("%zz")), units("%zz"));
    }
}
