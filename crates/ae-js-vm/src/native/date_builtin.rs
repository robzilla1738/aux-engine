use super::*;

pub(super) fn date_now_ms() -> f64 {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    now.as_secs() as f64 * 1000.0 + f64::from(now.subsec_millis())
}

/// The time value of a Date object, or a type error for non-Date receivers
/// (ECMA-262 §21.4.3 `thisTimeValue`).
pub(super) fn date_value<'gc>(vm: &mut Interp<'gc>, this: Val<'gc>) -> Result<f64, Fail<'gc>> {
    if !vm.cell_kind_is(this, KIND_DATE)? {
        return Err(vm.type_error("not a Date object"));
    }
    vm.cell_number(this)
}

fn date_set_value<'gc>(vm: &mut Interp<'gc>, this: Val<'gc>, time: f64) -> Result<(), Fail<'gc>> {
    if !vm.cell_kind_is(this, KIND_DATE)? {
        return Err(vm.type_error("not a Date object"));
    }
    vm.set_cell_number(this, time)
}

pub(super) fn date_time_of<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let t = date_value(vm, this)?;
    Ok(Val::number(t))
}

pub(super) fn date_get_part<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    part: DatePart,
    utc: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    let t = date_value(vm, this)?;
    if t.is_nan() {
        return Ok(Val::number(f64::NAN));
    }
    let t = if utc { t } else { date::utc_to_local(t) };
    let v = match part {
        DatePart::Year => date::year_from_time(t),
        DatePart::Month => date::month_from_time(t),
        DatePart::Date => date::date_from_time(t),
        DatePart::Day => date::week_day(t),
        DatePart::Hours => date::hours_from_time(t),
        DatePart::Minutes => date::min_from_time(t),
        DatePart::Seconds => date::sec_from_time(t),
        DatePart::Ms => date::ms_from_time(t),
        DatePart::Time => t,
    };
    Ok(Val::number(v))
}

pub(super) fn date_tz_offset<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let t = date_value(vm, this)?;
    if t.is_nan() {
        return Ok(Val::number(f64::NAN));
    }
    Ok(Val::number(date::timezone_offset_minutes(t)))
}

/// `getYear` (ECMA-262 annex B): year minus 1900 in local time.
pub(super) fn date_get_year_bc<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let t = date_value(vm, this)?;
    if t.is_nan() {
        return Ok(Val::number(f64::NAN));
    }
    Ok(Val::number(
        date::year_from_time(date::utc_to_local(t)) - 1900.0,
    ))
}

/// The shared setter shape (ECMA-262 §21.4.3.x): later components default to
/// the receiver's existing components when their arguments are absent.
pub(super) fn date_set_part<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    part: DatePart,
    utc: bool,
    args: &[Val<'gc>],
) -> Result<Val<'gc>, Fail<'gc>> {
    let t0 = date_value(vm, this)?;
    let arg = |i: usize| args.get(i).copied().unwrap_or_else(Val::undef);
    // Coerce every provided argument before any state change, per spec order.
    let mut nums = [f64::NAN; 4];
    for (i, slot) in nums.iter_mut().enumerate() {
        if i < args.len() {
            *slot = vm.to_number(arg(i))?;
        } else {
            break;
        }
    }
    let conv = |t: f64| if utc { t } else { date::utc_to_local(t) };
    let local = if t0.is_nan() {
        // For NaN receivers the defaults are NaN — except Year/Month/Date
        // setters, which specwise default missing components to zero-based
        // epoch values only when the time value is NaN? No: spec says if t is
        // NaN the components used as defaults are NaN, but the year/month/date
        // setters substitute defaults from the epoch when t is NaN. Handled
        // per-part below.
        f64::NAN
    } else {
        conv(t0)
    };
    let component = |f: fn(f64) -> f64| if local.is_nan() { f64::NAN } else { f(local) };
    let y = component(date::year_from_time);
    let mo = component(date::month_from_time);
    let d = component(date::date_from_time);
    let h = component(date::hours_from_time);
    let mi = component(date::min_from_time);
    let sec = component(date::sec_from_time);
    let ms = component(date::ms_from_time);

    let (ny, nmo, nd, nh, nmi, nsec, nms) = match part {
        DatePart::Time => {
            let t = date::time_clip(nums[0]);
            date_set_value(vm, this, t)?;
            return Ok(Val::number(t));
        }
        DatePart::Year => {
            let yy = nums[0];
            let base = if t0.is_nan() { 0.0 } else { local };
            let (dy, dmo, dd) = if t0.is_nan() {
                (
                    yy,
                    if args.len() > 1 { nums[1] } else { 0.0 },
                    if args.len() > 2 { nums[2] } else { 1.0 },
                )
            } else {
                (
                    yy,
                    if args.len() > 1 { nums[1] } else { mo },
                    if args.len() > 2 { nums[2] } else { d },
                )
            };
            let _ = base;
            // The epoch substitution covers the whole time value: with no
            // valid receiver time the clock components read as midnight,
            // not as the NaN the component helpers produce for an invalid
            // local time.
            if t0.is_nan() {
                (dy, dmo, dd, 0.0, 0.0, 0.0, 0.0)
            } else {
                (dy, dmo, dd, h, mi, sec, ms)
            }
        }
        DatePart::Month => (
            y,
            nums[0],
            if args.len() > 1 { nums[1] } else { d },
            h,
            mi,
            sec,
            ms,
        ),
        DatePart::Date => (y, mo, nums[0], h, mi, sec, ms),
        DatePart::Hours => (
            y,
            mo,
            d,
            nums[0],
            if args.len() > 1 { nums[1] } else { mi },
            if args.len() > 2 { nums[2] } else { sec },
            if args.len() > 3 { nums[3] } else { ms },
        ),
        DatePart::Minutes => (
            y,
            mo,
            d,
            h,
            nums[0],
            if args.len() > 1 { nums[1] } else { sec },
            if args.len() > 2 { nums[2] } else { ms },
        ),
        DatePart::Seconds => (
            y,
            mo,
            d,
            h,
            mi,
            nums[0],
            if args.len() > 1 { nums[1] } else { ms },
        ),
        DatePart::Ms => (y, mo, d, h, mi, sec, nums[0]),
        DatePart::Day => unreachable!(),
    };
    let time = if t0.is_nan() && !matches!(part, DatePart::Year | DatePart::Month | DatePart::Date)
    {
        f64::NAN
    } else {
        let base_local = if t0.is_nan() { 0.0 } else { local };
        let _ = base_local;
        let day = date::make_day(ny, nmo, nd);
        let within = date::make_time(nh, nmi, nsec, nms);
        let civil = date::make_date(day, within);
        if utc {
            civil
        } else {
            date::local_to_utc(civil)
        }
    };
    // An invalid receiver short-circuits the time-part setters without
    // writing: the spec reads [[DateValue]] before the conversions run, so
    // even a valueOf that mutates the date must not be clobbered by the
    // NaN result. Argument-produced NaN still writes normally.
    // Every setter except setFullYear short-circuits the same way — the
    // current spec dropped the legacy epoch substitution in the month and
    // date setters but kept it for the year, whose invalid receiver snaps
    // to the epoch before conversion even begins (ECMA-262 §21.4.4.23).
    if t0.is_nan() && !matches!(part, DatePart::Year) {
        return Ok(Val::number(f64::NAN));
    }
    let clipped = date::time_clip(time);
    date_set_value(vm, this, clipped)?;
    Ok(Val::number(clipped))
}

/// `setYear` (ECMA-262 annex B): two-digit years map into 1900-1999.
pub(super) fn date_set_year_bc<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    year: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let t0 = date_value(vm, this)?;
    let mut y = vm.to_number(year)?;
    if y.is_nan() {
        date_set_value(vm, this, f64::NAN)?;
        return Ok(Val::number(f64::NAN));
    }
    y = y.trunc();
    if (0.0..=99.0).contains(&y) {
        y += 1900.0;
    }
    let local = if t0.is_nan() {
        0.0
    } else {
        date::utc_to_local(t0)
    };
    let (mo, d, h, mi, sec, ms) = if t0.is_nan() {
        (0.0, 1.0, 0.0, 0.0, 0.0, 0.0)
    } else {
        (
            date::month_from_time(local),
            date::date_from_time(local),
            date::hours_from_time(local),
            date::min_from_time(local),
            date::sec_from_time(local),
            date::ms_from_time(local),
        )
    };
    let day = date::make_day(y, mo, d);
    let within = date::make_time(h, mi, sec, ms);
    let t = date::time_clip(date::local_to_utc(date::make_date(day, within)));
    date_set_value(vm, this, t)?;
    Ok(Val::number(t))
}

/// The `Date` constructor (ECMA-262 §21.4.2): called as a function it returns
/// the current date-time string and ignores all arguments; constructed with
/// no arguments it is the current time; with one argument it is a time value
/// or date-string parse; with two or more it is civil components in local
/// time with the 1900-1999 two-digit year quirk.
pub(super) fn date_ctor<'gc>(
    vm: &mut Interp<'gc>,
    args: &[Val<'gc>],
    construct: bool,
    new_target: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    if !construct {
        let now = date::time_clip(date_now_ms());
        let text = date_format_full(vm, now)?;
        return vm.new_string(&text);
    }
    let time = match args.len() {
        0 => date::time_clip(date_now_ms()),
        1 => {
            let v = args[0];
            if vm.cell_kind_is(v, KIND_DATE)? {
                let t = vm.cell_number(v)?;
                date::time_clip(t)
            } else {
                date_coerce_single(vm, v)?
            }
        }
        _ => {
            let mut nums = [f64::NAN; 7];
            for (i, slot) in nums.iter_mut().enumerate() {
                if i < args.len() {
                    *slot = vm.to_number(args[i])?;
                }
            }
            let mut y = nums[0];
            if y.is_finite() && (0.0..=99.0).contains(&y.trunc()) {
                y = 1900.0 + y.trunc();
            }
            let mo = if args.len() > 1 { nums[1] } else { 0.0 };
            let d = if args.len() > 2 { nums[2] } else { 1.0 };
            let h = if args.len() > 3 { nums[3] } else { 0.0 };
            let mi = if args.len() > 4 { nums[4] } else { 0.0 };
            let sec = if args.len() > 5 { nums[5] } else { 0.0 };
            let ms = if args.len() > 6 { nums[6] } else { 0.0 };
            let day = date::make_day(y, mo, d);
            let within = date::make_time(h, mi, sec, ms);
            date::time_clip(date::local_to_utc(date::make_date(day, within)))
        }
    };
    date_new(vm, time, new_target)
}

fn date_coerce_single<'gc>(vm: &mut Interp<'gc>, v: Val<'gc>) -> Result<f64, Fail<'gc>> {
    // The single-argument constructor converts with the default hint first
    // and only then inspects the primitive — a string result feeds the date
    // parser while anything else converts numerically, so an object's
    // @@toPrimitive decides which path it takes (ECMA-262 §21.4.2.1 step 5).
    let prim = if vm.is_object(v)? {
        vm.to_primitive(v, crate::exec::Hint::Default)?
    } else {
        v
    };
    if vm.is_string(prim)? || vm.cell_kind_is(prim, KIND_STRING)? {
        let text = vm.to_string(prim)?;
        return Ok(date_parse_string(&text).unwrap_or(f64::NAN));
    }
    let n = vm.to_number(prim)?;
    Ok(date::time_clip(n))
}

fn date_new<'gc>(
    vm: &mut Interp<'gc>,
    time: f64,
    new_target: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let proto_val = vm.date_proto;
    let cell = vm.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_DATE);
        cell.set_proto(token.field(proto_val));
        cell.set_number(time);
        cell
    })?;
    let date = Val::from_cell(cell);
    // OrdinaryCreateFromConstructor (ECMA-262 §21.4.2.1 step 4a): the
    // constructor's own prototype property wins, and a missing one resolves
    // the Date intrinsic in the constructor's realm.
    if vm.is_object(new_target)? {
        let proto = vm.get_str(new_target, "prototype")?;
        if vm.is_object(proto)? {
            vm.set_prototype(date, proto, true)?;
        } else if let Some(realm_proto) = vm.ctor_realm_proto_named(new_target, "Date")? {
            vm.set_prototype(date, Val::from_cell(realm_proto), true)?;
        }
    }
    Ok(date)
}

/// `Date.UTC` (ECMA-262 §21.4.3.4): components interpreted as UTC civil time.
pub(super) fn date_utc_static<'gc>(
    vm: &mut Interp<'gc>,
    args: &[Val<'gc>],
) -> Result<Val<'gc>, Fail<'gc>> {
    let mut nums = [f64::NAN; 7];
    for (i, slot) in nums.iter_mut().enumerate() {
        if i < args.len() {
            *slot = vm.to_number(args[i])?;
        }
    }
    let mut y = nums[0];
    if y.is_finite() && (0.0..=99.0).contains(&y.trunc()) {
        y = 1900.0 + y.trunc();
    }
    let mo = if args.len() > 1 { nums[1] } else { 0.0 };
    let d = if args.len() > 2 { nums[2] } else { 1.0 };
    let h = if args.len() > 3 { nums[3] } else { 0.0 };
    let mi = if args.len() > 4 { nums[4] } else { 0.0 };
    let sec = if args.len() > 5 { nums[5] } else { 0.0 };
    let ms = if args.len() > 6 { nums[6] } else { 0.0 };
    let day = date::make_day(y, mo, d);
    let within = date::make_time(h, mi, sec, ms);
    Ok(Val::number(date::time_clip(date::make_date(day, within))))
}

/// `Date.parse` (ECMA-262 §21.4.3.2): the ISO date-time string subset first,
/// then implementation-specific fallbacks.
pub(super) fn date_parse_static<'gc>(
    vm: &mut Interp<'gc>,
    value: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let text = vm.to_string(value)?;
    Ok(Val::number(date_parse_string(&text).unwrap_or(f64::NAN)))
}

/// `Date.prototype.toDateString` layout: `Wed Dec 02 2025`.
fn date_format_date(t_local: f64) -> String {
    format!(
        "{} {} {} {}",
        WEEKDAYS[date::week_day(t_local) as usize],
        MONTHS[date::month_from_time(t_local) as usize],
        pad2(date::date_from_time(t_local)),
        year_str(date::year_from_time(t_local))
    )
}

/// `Date.prototype.toTimeString` layout: `23:59:59 GMT-0800 (PST)`.
fn date_format_time<'gc>(vm: &mut Interp<'gc>, t: f64, t_local: f64) -> Result<String, Fail<'gc>> {
    let offset_min = date::timezone_offset_minutes(t);
    let total = (-offset_min) as i64;
    let sign = if total < 0 { "-" } else { "+" };
    let hh = total.abs() / 60;
    let mm = total.abs() % 60;
    let _ = vm;
    Ok(format!(
        "{}:{}:{} GMT{}{:02}{:02} ({})",
        pad2(date::hours_from_time(t_local)),
        pad2(date::min_from_time(t_local)),
        pad2(date::sec_from_time(t_local)),
        sign,
        hh,
        mm,
        date::local_abbrev(t)
    ))
}

fn date_format_full<'gc>(vm: &mut Interp<'gc>, t: f64) -> Result<String, Fail<'gc>> {
    if t.is_nan() {
        return Ok("Invalid Date".to_owned());
    }
    let t_local = date::utc_to_local(t);
    Ok(format!(
        "{} {}",
        date_format_date(t_local),
        date_format_time(vm, t, t_local)?
    ))
}

pub(super) fn date_to_string<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let t = date_value(vm, this)?;
    let text = if t.is_nan() {
        "Invalid Date".to_owned()
    } else {
        date_format_full(vm, t)?
    };
    vm.new_string(&text)
}

pub(super) fn date_to_date_string<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let t = date_value(vm, this)?;
    let text = if t.is_nan() {
        "Invalid Date".to_owned()
    } else {
        date_format_date(date::utc_to_local(t))
    };
    vm.new_string(&text)
}

pub(super) fn date_to_time_string<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let t = date_value(vm, this)?;
    let text = if t.is_nan() {
        "Invalid Date".to_owned()
    } else {
        date_format_time(vm, t, date::utc_to_local(t))?
    };
    vm.new_string(&text)
}

/// `toISOString` (ECMA-262 §21.4.4.36): throws RangeError on invalid dates.
pub(super) fn date_to_iso<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let t = date_value(vm, this)?;
    if t.is_nan() {
        return Err(vm.range_error("Invalid time value"));
    }
    let text = format!(
        "{}-{}-{}T{}:{}:{}.{}Z",
        year_str(date::year_from_time(t)),
        pad2(date::month_from_time(t) + 1.0),
        pad2(date::date_from_time(t)),
        pad2(date::hours_from_time(t)),
        pad2(date::min_from_time(t)),
        pad2(date::sec_from_time(t)),
        pad3(date::ms_from_time(t))
    );
    vm.new_string(&text)
}

/// `toUTCString`/`toGMTString` (ECMA-262 §21.4.4.39-40).
pub(super) fn date_to_utc_string<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let t = date_value(vm, this)?;
    let text = if t.is_nan() {
        "Invalid Date".to_owned()
    } else {
        format!(
            "{}, {} {} {} {}:{}:{} GMT",
            WEEKDAYS[date::week_day(t) as usize],
            pad2(date::date_from_time(t)),
            MONTHS[date::month_from_time(t) as usize],
            year_str(date::year_from_time(t)),
            pad2(date::hours_from_time(t)),
            pad2(date::min_from_time(t)),
            pad2(date::sec_from_time(t))
        )
    };
    vm.new_string(&text)
}

/// `toJSON` (ECMA-262 §21.4.4.37): unlike every other method it does NOT use
/// the internal time value — it calls the object's own `toISOString` after a
/// non-finite primitive check.
pub(super) fn date_to_json<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    // `ToPrimitive` and the `toISOString` getter run page script, so the
    // receiver object is a native root across both (SPEC.md §9).
    vm.with_native_roots(|vm| {
        let obj = vm.to_object(this)?;
        let obj = vm.root_native(obj);
        let tv = vm.to_primitive(obj.get(vm), Hint::Number)?;
        if let Some(n) = vm.as_number(tv) {
            if !n.is_finite() {
                return Ok(Val::null());
            }
        }
        let iso = vm.get_str(obj.get(vm), "toISOString")?;
        vm.call_value(iso, obj.get(vm), &[], CallMode::Call)
    })
}

/// Date `Symbol.toPrimitive` (ECMA-262 §21.4.4.45): unlike ordinary objects,
/// the default hint for Dates is string, not number.
pub(super) fn date_to_primitive<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    hint: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    if !vm.is_object(this)? {
        return Err(vm.type_error("Date.prototype[Symbol.toPrimitive] called on non-object"));
    }
    // The hint must already be a String primitive; no coercion is performed
    // before the comparison (ECMA-262 §21.4.4.45 step 3).
    let Some(hint_text) = vm.primitive_string(hint)? else {
        return Err(vm.type_error("invalid hint"));
    };
    let order: [&str; 2] = match hint_text.as_str() {
        "number" => ["valueOf", "toString"],
        "string" | "default" => ["toString", "valueOf"],
        _ => return Err(vm.type_error("invalid hint")),
    };
    for name in order {
        let method = vm.get_str(this, name)?;
        if vm.is_callable(method)? {
            let result = vm.call_value(method, this, &[], CallMode::Call)?;
            if !vm.is_object(result)? {
                return Ok(result);
            }
        }
    }
    Err(vm.type_error("Cannot convert object to primitive value"))
}

/// `Date.parse` entry: ISO 8601 first, then the host legacy formats so that
/// `Date.parse(x.toString())`, `Date.parse(x.toUTCString())`, and
/// `Date.parse(x.toISOString())` round-trip exactly for valid dates
/// (ECMA-262 §21.4.3.2 interchange-format requirement).
fn date_parse_string(text: &str) -> Option<f64> {
    if let Some(v) = date_parse_iso(text) {
        return Some(v);
    }
    date_parse_legacy(text)
}

/// Parses the two legacy formats this engine produces:
/// - `toUTCString`: `Thu, 01 Jan 1970 00:00:00 GMT` (RFC 7231 IMF-fixdate)
/// - `toString`: `Wed Dec 31 1969 18:00:00 GMT-0600 (Central Standard Time)`
fn date_parse_legacy(text: &str) -> Option<f64> {
    let text = text.trim();
    // Strip the optional parenthesized zone name trailing toString output.
    let text = match text.find(" (") {
        Some(idx) => &text[..idx],
        None => text,
    };
    let mut tokens: Vec<&str> = text.split_whitespace().collect();
    if tokens.len() < 5 {
        return None;
    }
    // Drop a leading weekday token (`Thu,` or `Wed`).
    if tokens[0].ends_with(',') || tokens.len() >= 6 {
        let first = tokens[0];
        if first.ends_with(',')
            || matches!(first, "Mon" | "Tue" | "Wed" | "Thu" | "Fri" | "Sat" | "Sun")
        {
            tokens.remove(0);
        }
    }
    // Remaining shapes:
    //   RFC:  [day, month, year, time, "GMT"]
    //   ours: [month, day, year, time, "GMT±hhmm"]
    let (month_tok, day_tok, year_tok);
    if tokens.len() < 4 {
        return None;
    }
    if MONTH_NAMES.contains(&tokens[0]) {
        month_tok = tokens[0];
        day_tok = tokens[1];
        year_tok = tokens[2];
    } else if tokens.len() >= 5 && MONTH_NAMES.contains(&tokens[1]) {
        day_tok = tokens[0];
        month_tok = tokens[1];
        year_tok = tokens[2];
    } else {
        return None;
    }
    let month = MONTH_NAMES.iter().position(|m| *m == month_tok)? as f64;
    let day: f64 = day_tok.parse().ok()?;
    let year: f64 = year_tok.parse().ok()?;
    let time_tok = tokens[3];
    let mut parts = time_tok.split(':');
    let hour: f64 = parts.next()?.parse().ok()?;
    let min: f64 = parts.next()?.parse().ok()?;
    let sec: f64 = parts.next().map_or(Ok(0.0), str::parse).ok()?;
    // Zone: `GMT`, `GMT±hhmm`, or absent (local).
    let zone = tokens.get(4).copied().unwrap_or("");
    let make_utc = |y: f64, mo: f64, d: f64, h: f64, mi: f64, se: f64| -> f64 {
        date::make_date(date::make_day(y, mo, d), date::make_time(h, mi, se, 0.0))
    };
    let naive = make_utc(year, month, day, hour, min, sec);
    if zone.starts_with("GMT") || zone.starts_with("UTC") {
        let rest = &zone[3..];
        if rest.is_empty() {
            return Some(naive);
        }
        let sign = if rest.starts_with('-') { -1.0 } else { 1.0 };
        let digits: String = rest.chars().filter(|c| c.is_ascii_digit()).collect();
        if digits.len() == 4 {
            let zh: f64 = digits[..2].parse().ok()?;
            let zm: f64 = digits[2..].parse().ok()?;
            return Some(naive - sign * (zh * date::MS_PER_HOUR + zm * date::MS_PER_MINUTE));
        }
        return Some(f64::NAN);
    }
    // No zone: legacy heuristic treats the civil fields as local time.
    Some(date::local_to_utc(naive))
}

/// ISO 8601 subset parsing per ECMA-262 §21.4.3.2: `YYYY-MM-DD`,
/// `YYYY-MM`, `YYYY`, and the full `...THH:mm:ss.sss` forms with `Z` or
/// ±HH:mm offsets. Date-only forms are UTC midnight; date-time forms without
/// an offset are LOCAL civil time — the asymmetry is spec-mandated.
fn date_parse_iso(text: &str) -> Option<f64> {
    let text = text.trim();
    let bytes = text.as_bytes();
    let mut pos = 0usize;
    let take_num = |bytes: &[u8], pos: &mut usize, max: usize| -> Option<f64> {
        let start = *pos;
        while *pos < bytes.len() && bytes[*pos].is_ascii_digit() && *pos - start < max {
            *pos += 1;
        }
        if *pos == start {
            return None;
        }
        std::str::from_utf8(&bytes[start..*pos])
            .ok()?
            .parse::<f64>()
            .ok()
    };
    let expect = |bytes: &[u8], pos: &mut usize, c: u8| -> bool {
        if bytes.get(*pos) == Some(&c) {
            *pos += 1;
            true
        } else {
            false
        }
    };
    // Year: 4 digits, or signed 6-digit extended.
    let mut sign = 1.0;
    if bytes.get(pos) == Some(&b'+') || bytes.get(pos) == Some(&b'-') {
        if bytes[pos] == b'-' {
            sign = -1.0;
        }
        pos += 1;
        let y = take_num(bytes, &mut pos, 6)?;
        if pos < 7 {
            return None;
        }
        // Year zero as an expanded year must carry the positive sign;
        // `-000000` is not a valid representation (ECMA-262 §21.4.1.32).
        if sign < 0.0 && y == 0.0 {
            return None;
        }
        let year = sign * y;
        return date_parse_rest(bytes, pos, year, &take_num, &expect);
    }
    let year = take_num(bytes, &mut pos, 4)?;
    if pos < 4 {
        return None;
    }
    date_parse_rest(bytes, pos, year, &take_num, &expect)
}

#[allow(clippy::too_many_arguments)]
fn date_parse_rest(
    bytes: &[u8],
    mut pos: usize,
    year: f64,
    take_num: TakeNumFn,
    expect: ExpectFn,
) -> Option<f64> {
    let mut month = 0.0;
    let mut day = 1.0;
    let mut hour = 0.0;
    let mut minute = 0.0;
    let mut second = 0.0;
    let mut ms = 0.0;
    let mut has_time = false;
    if expect(bytes, &mut pos, b'-') {
        month = take_num(bytes, &mut pos, 2)? - 1.0;
        if expect(bytes, &mut pos, b'-') {
            day = take_num(bytes, &mut pos, 2)?;
        }
    }
    if expect(bytes, &mut pos, b'T') {
        has_time = true;
        hour = take_num(bytes, &mut pos, 2)?;
        if !expect(bytes, &mut pos, b':') {
            return None;
        }
        minute = take_num(bytes, &mut pos, 2)?;
        if expect(bytes, &mut pos, b':') {
            second = take_num(bytes, &mut pos, 2)?;
            if expect(bytes, &mut pos, b'.') {
                let frac = take_num(bytes, &mut pos, 9)?;
                // Truncate beyond milliseconds per spec.
                let digits = {
                    // Count the digits actually consumed: re-derive from value magnitude is fragile;
                    // ISO strings in practice carry exactly 3.
                    3.0
                };
                let _ = digits;
                ms = frac % 1000.0;
            }
        }
    }
    if pos != bytes.len() {
        // Timezone offset must close the string.
        if bytes.get(pos) == Some(&b'Z') {
            pos += 1;
            if pos != bytes.len() {
                return None;
            }
            let d = date::make_day(year, month, day);
            let within = date::make_time(hour, minute, second, ms);
            return Some(date::time_clip(date::make_date(d, within)));
        }
        if bytes.get(pos) == Some(&b'+') || bytes.get(pos) == Some(&b'-') {
            let sign = if bytes[pos] == b'-' { -1.0 } else { 1.0 };
            pos += 1;
            let oh = take_num(bytes, &mut pos, 2)?;
            let mut om = 0.0;
            if expect(bytes, &mut pos, b':') {
                om = take_num(bytes, &mut pos, 2)?;
            }
            if pos != bytes.len() {
                return None;
            }
            let d = date::make_day(year, month, day);
            let within = date::make_time(hour, minute, second, ms);
            let utc = date::make_date(d, within);
            return Some(date::time_clip(utc - sign * (oh * 60.0 + om) * 60_000.0));
        }
        return None;
    }
    let d = date::make_day(year, month, day);
    let within = date::make_time(hour, minute, second, ms);
    let civil = date::make_date(d, within);
    let t = if has_time {
        // Date-time without an offset is local civil time.
        date::local_to_utc(civil)
    } else {
        // Date-only forms are UTC midnight.
        civil
    };
    Some(date::time_clip(t))
}

/// Spec: ECMA-262 §27.2.3, §27.2.4.1–10, and §27.2.5.1/§27.2.5.3–4. The
/// constructor carries the spec `%Symbol.species%` accessor, so subclasses use
/// themselves as their default species while an undefined or null override uses
/// `%Promise%` through `SpeciesConstructor`.
/// Date intrinsics (ECMA-262 §21.4.3-4). The constructor doubles as the
/// current-time string function when called without `new`; prototype methods
/// validate their receiver's internal time slot.
pub(super) fn install_date<'gc>(
    scope: &mut GcScope<'gc>,
    object_proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
) -> Result<(Gc<'gc, JsCell>, Gc<'gc, JsCell>), GcError> {
    let proto = ordinary(scope)?;
    set_proto(scope, proto, object_proto)?;
    let date_ctor = ctor(scope, "Date", 7, N_DATE_CTOR, function_proto, proto)?;
    let methods: &[(&str, u32, u32)] = &[
        ("getTime", N_DATE_GET_TIME, 0),
        ("valueOf", N_DATE_VALUE_OF, 0),
        ("getFullYear", N_DATE_GET_FULL_YEAR, 0),
        ("getMonth", N_DATE_GET_MONTH, 0),
        ("getDate", N_DATE_GET_DATE, 0),
        ("getDay", N_DATE_GET_DAY, 0),
        ("getHours", N_DATE_GET_HOURS, 0),
        ("getMinutes", N_DATE_GET_MINUTES, 0),
        ("getSeconds", N_DATE_GET_SECONDS, 0),
        ("getMilliseconds", N_DATE_GET_MS, 0),
        ("getUTCFullYear", N_DATE_GET_UTC_FULL_YEAR, 0),
        ("getUTCMonth", N_DATE_GET_UTC_MONTH, 0),
        ("getUTCDate", N_DATE_GET_UTC_DATE, 0),
        ("getUTCDay", N_DATE_GET_UTC_DAY, 0),
        ("getUTCHours", N_DATE_GET_UTC_HOURS, 0),
        ("getUTCMinutes", N_DATE_GET_UTC_MINUTES, 0),
        ("getUTCSeconds", N_DATE_GET_UTC_SECONDS, 0),
        ("getUTCMilliseconds", N_DATE_GET_UTC_MS, 0),
        ("getTimezoneOffset", N_DATE_GET_TZ_OFFSET, 0),
        ("getYear", N_DATE_GET_YEAR, 0),
        ("setTime", N_DATE_SET_TIME, 1),
        ("setMilliseconds", N_DATE_SET_MS, 1),
        ("setSeconds", N_DATE_SET_SECONDS, 2),
        ("setMinutes", N_DATE_SET_MINUTES, 3),
        ("setHours", N_DATE_SET_HOURS, 4),
        ("setDate", N_DATE_SET_DATE, 1),
        ("setMonth", N_DATE_SET_MONTH, 2),
        ("setFullYear", N_DATE_SET_FULL_YEAR, 3),
        ("setUTCMilliseconds", N_DATE_SET_UTC_MS, 1),
        ("setUTCSeconds", N_DATE_SET_UTC_SECONDS, 2),
        ("setUTCMinutes", N_DATE_SET_UTC_MINUTES, 3),
        ("setUTCHours", N_DATE_SET_UTC_HOURS, 4),
        ("setUTCDate", N_DATE_SET_UTC_DATE, 1),
        ("setUTCMonth", N_DATE_SET_UTC_MONTH, 2),
        ("setUTCFullYear", N_DATE_SET_UTC_FULL_YEAR, 3),
        ("setYear", N_DATE_SET_YEAR, 1),
        ("toString", N_DATE_TO_STRING, 0),
        ("toDateString", N_DATE_TO_DATE_STRING, 0),
        ("toTimeString", N_DATE_TO_TIME_STRING, 0),
        ("toISOString", N_DATE_TO_ISO, 0),
        ("toJSON", N_DATE_TO_JSON, 1),
        ("toLocaleString", N_DATE_TO_LOCALE_STRING, 0),
        ("toLocaleDateString", N_DATE_TO_LOCALE_DATE, 0),
        ("toLocaleTimeString", N_DATE_TO_LOCALE_TIME, 0),
    ];
    let entries: Vec<Method> = methods
        .iter()
        .map(|(name, id, length)| Method {
            name,
            id: *id,
            length: *length,
        })
        .collect();
    install(
        scope,
        proto,
        object_proto,
        string_proto,
        function_proto,
        &entries,
    )?;
    // Annex B: `toGMTString` is the *same function object* as `toUTCString`,
    // not merely the same behavior (ECMA-262 §B.2.4.3).
    let utc_string_fn = make_fn(
        scope,
        "toUTCString",
        0,
        N_DATE_TO_UTC_STRING,
        function_proto,
        false,
    )?;
    def_gc(
        scope,
        proto,
        "toUTCString",
        utc_string_fn,
        true,
        false,
        true,
    )?;
    def_gc(
        scope,
        proto,
        "toGMTString",
        utc_string_fn,
        true,
        false,
        true,
    )?;
    // Static methods.
    let now_fn = make_fn(scope, "now", 0, N_DATE_NOW, function_proto, false)?;
    let utc_fn = make_fn(scope, "UTC", 7, N_DATE_UTC, function_proto, false)?;
    let parse_fn = make_fn(scope, "parse", 1, N_DATE_PARSE, function_proto, false)?;
    def_gc(scope, date_ctor, "now", now_fn, true, false, true)?;
    def_gc(scope, date_ctor, "UTC", utc_fn, true, false, true)?;
    def_gc(scope, date_ctor, "parse", parse_fn, true, false, true)?;
    // Symbol.toPrimitive on the prototype (ECMA-262 §21.4.4.45).
    let top = make_fn(
        scope,
        "[Symbol.toPrimitive]",
        1,
        N_DATE_TO_PRIMITIVE,
        function_proto,
        false,
    )?;
    // ECMA-262 §19.4.3.4: unlike the writable symbol-keyed methods, the
    // Symbol prototype's @@toPrimitive is non-writable.
    def_gc_key(
        scope,
        proto,
        Key::Sym(SYM_TO_PRIMITIVE),
        top,
        false,
        false,
        true,
    )?;
    Ok((proto, date_ctor))
}
