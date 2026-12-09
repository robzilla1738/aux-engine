//! `Intl.DateTimeFormat` — ECMA-402 §11 (DateTimeFormat Objects), backed by
//! the CLDR semantic skeletons, calendar arithmetic, names and time-zone
//! display data of `icu_datetime`, `icu_calendar` and `icu_time`.
//!
//! The format a constructor resolves to is a CLDR date-time pattern: ICU4X
//! selects the locale's pattern for the requested field set, and the
//! per-field widths ECMA-402 exposes (`2-digit`, `narrow`, …) are then applied
//! to that pattern, which ICU4X formats through its pattern API.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use ae_gc::{Gc, GcError};
use icu_calendar::cal::{
    Buddhist, ChineseTraditional, Coptic, Ethiopian, EthiopianEraStyle, Gregorian, Hebrew, Hijri,
    Indian, Japanese, KoreanTraditional, Persian, Roc, hijri,
};
use icu_calendar::types::RataDie;
use icu_calendar::{AnyCalendarKind, Date, Iso};
use icu_datetime::DateTimeFormatter;
use icu_datetime::fieldsets::builder::{DateFields, FieldSetBuilder, ZoneStyle};
use icu_datetime::fieldsets::enums::CompositeFieldSet;
use icu_datetime::fieldsets::{
    D, DE, DET, DT, E, ET, M, MD, MDE, MDET, MDT, T, Y, YM, YMD, YMDE, YMDET, YMDT,
};
use icu_datetime::options::{Length, SubsecondDigits, TimePrecision, YearStyle};
use icu_datetime::pattern::{DateTimePattern, FixedCalendarDateTimeNames};
use icu_datetime::range::DateRangeFormatter;
use icu_locale::Locale;
use icu_time::zone::UtcOffset;
use icu_time::zone::iana::IanaParserExtended;
use icu_time::{Time, TimeZone, ZonedDateTime};
use writeable::{TryWriteable, Writeable};

use super::number::{numbering_system_data, numbering_system_option};
use super::{
    Boot, Call, FPart, N_INTL_BASE, Slots, bound_function, canonicalize_locale_list, chain_legacy,
    coerce_options_to_object, create_instance, get_bool_option, get_locale_matcher,
    get_number_option, get_string_option, home_of, option_value, parts_array, parts_text,
    require_slots, resolve_locale, set_home, set_slots, set_string, slot, supported_locales_of,
    tag, unwrap_legacy,
};
use crate::cell::JsCell;
use crate::date::{TzZone, time_clip};
use crate::exec::{Fail, Interp, Val};
use crate::temporal::{self, Class, DateTimeFormatValue};

pub(crate) const SVC_DATE_TIME_FORMAT: u32 = 9;
const N_BASE: u32 = N_INTL_BASE + 900;
const N_CTOR: u32 = N_BASE;
const N_SUPPORTED_LOCALES_OF: u32 = N_BASE + 1;
const N_GET_FORMAT: u32 = N_BASE + 2;
const N_BOUND_FORMAT: u32 = N_BASE + 3;
const N_FORMAT_TO_PARTS: u32 = N_BASE + 4;
const N_FORMAT_RANGE: u32 = N_BASE + 5;
const N_FORMAT_RANGE_TO_PARTS: u32 = N_BASE + 6;
const N_RESOLVED_OPTIONS: u32 = N_BASE + 7;
pub(super) const N_END: u32 = N_BASE + 100;

const MS_PER_DAY: i64 = 86_400_000;
/// Rata Die of 1970-01-01 (R.D. 1 is 0001-01-01 ISO).
const UNIX_EPOCH_RATA_DIE: i64 = 719_163;

/// Installs `Intl.DateTimeFormat` (ECMA-402 §11.2–§11.3).
pub(super) fn install<'gc>(boot: &mut Boot<'_, 'gc>, intl: Gc<'gc, JsCell>) -> Result<(), GcError> {
    let (ctor, proto) = boot.service(intl, "DateTimeFormat", 0, N_CTOR)?;
    boot.method(ctor, "supportedLocalesOf", 1, N_SUPPORTED_LOCALES_OF)?;
    boot.tag(proto, "Intl.DateTimeFormat")?;
    boot.getter(proto, "format", N_GET_FORMAT)?;
    boot.method(proto, "formatToParts", 1, N_FORMAT_TO_PARTS)?;
    boot.method(proto, "formatRange", 2, N_FORMAT_RANGE)?;
    boot.method(proto, "formatRangeToParts", 2, N_FORMAT_RANGE_TO_PARTS)?;
    boot.method(proto, "resolvedOptions", 0, N_RESOLVED_OPTIONS)?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Time zones
// ---------------------------------------------------------------------------

/// Spec: ECMA-262 §21.4.1.33.1 IsTimeZoneOffsetString, restricted by
/// ECMA-402 §11.1.2 step 31 to minute precision. Returns the offset in
/// minutes for `±HH`, `±HHMM` and `±HH:MM`.
fn parse_offset_zone(text: &str) -> Option<i32> {
    let bytes = text.as_bytes();
    let sign = match bytes.first()? {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let digits = |at: usize| -> Option<i32> {
        let (a, b) = (*bytes.get(at)?, *bytes.get(at + 1)?);
        (a.is_ascii_digit() && b.is_ascii_digit())
            .then(|| i32::from(a - b'0') * 10 + i32::from(b - b'0'))
    };
    let hours = digits(1)?;
    let minutes = match bytes.len() {
        3 => 0,
        5 => digits(3)?,
        6 if bytes[3] == b':' => digits(4)?,
        _ => return None,
    };
    (hours < 24 && minutes < 60).then_some(sign * (hours * 60 + minutes))
}

/// Canonical text of an offset time zone: `+HH:MM`.
fn offset_zone_name(minutes: i32) -> String {
    let sign = if minutes < 0 { '-' } else { '+' };
    let magnitude = minutes.abs();
    format!("{sign}{:02}:{:02}", magnitude / 60, magnitude % 60)
}

/// Spec: ECMA-402 §11.1.2 step 31 — the canonical identifier of the
/// `timeZone` option value, either an offset or a named zone.
fn time_zone_from_option<'gc>(vm: &mut Interp<'gc>, value: Val<'gc>) -> Result<String, Fail<'gc>> {
    let text = vm.to_string(value)?;
    if let Some(minutes) = parse_offset_zone(&text) {
        return Ok(offset_zone_name(minutes));
    }
    match named_time_zone(&text) {
        Some((normalized, canonical, _)) if zone_is_usable(&normalized, &canonical) => {
            Ok(normalized)
        }
        _ => Err(vm.range_error(&format!("invalid time zone: {text}"))),
    }
}

/// Spec: ECMA-262 §21.4.1.20 GetAvailableNamedTimeZoneIdentifier — the
/// case-normalized identifier and its primary (canonical) identifier from
/// the IANA table shipped with ICU4X.
pub(crate) fn named_time_zone(text: &str) -> Option<(String, String, TimeZone)> {
    let parser = IanaParserExtended::new();
    let found = parser.parse(text);
    if found.time_zone == TimeZone::UNKNOWN {
        return None;
    }
    // ECMA-402 §6.5.2: the three UTC spellings are their own identifiers.
    let normalized = found.normalized;
    Some((
        normalized.to_owned(),
        found.canonical.to_owned(),
        found.time_zone,
    ))
}

/// Whether `canonical` names a zone that is UTC by definition.
fn is_utc_zone(canonical: &str) -> bool {
    matches!(
        canonical,
        "UTC"
            | "Etc/UTC"
            | "Etc/GMT"
            | "GMT"
            | "Etc/UCT"
            | "Etc/Zulu"
            | "Etc/Universal"
            | "Etc/Greenwich"
    )
}

/// Transition rules of the named zone from the host tz database. Only
/// identifiers taken from the ICU4X IANA table reach the file system.
fn zone_rules(identifier: &str) -> Option<Arc<TzZone>> {
    static CACHE: OnceLock<Mutex<HashMap<String, Option<Arc<TzZone>>>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = cache.lock().ok()?;
    if let Some(entry) = guard.get(identifier) {
        return entry.clone();
    }
    let loaded = [
        "/usr/share/zoneinfo",
        "/usr/lib/zoneinfo",
        "/usr/share/lib/zoneinfo",
        "/etc/zoneinfo",
    ]
    .iter()
    .find_map(|root| std::fs::read(format!("{root}/{identifier}")).ok())
    .and_then(|data| TzZone::parse(&data))
    .map(Arc::new);
    guard.insert(identifier.to_owned(), loaded.clone());
    loaded
}

/// The IANA zones the host tz database (`zone.tab`) assigns to an ISO 3166
/// region, sorted by code unit.
pub(super) fn region_time_zones(region: &str) -> Result<Vec<String>, String> {
    let table = [
        "/usr/share/zoneinfo",
        "/usr/lib/zoneinfo",
        "/usr/share/lib/zoneinfo",
        "/etc/zoneinfo",
    ]
    .iter()
    .find_map(|root| std::fs::read_to_string(format!("{root}/zone.tab")).ok())
    .ok_or_else(|| "the host time zone database has no zone.tab".to_owned())?;
    let mut zones: Vec<String> = table
        .lines()
        .filter(|line| !line.starts_with('#'))
        .filter_map(|line| {
            let mut columns = line.split('\t');
            let code = columns.next()?;
            let zone = columns.nth(1)?;
            (code == region).then(|| zone.to_owned())
        })
        .collect();
    zones.sort();
    Ok(zones)
}

/// Whether offsets for the named zone can be computed on this host.
fn zone_is_usable(normalized: &str, canonical: &str) -> bool {
    is_utc_zone(canonical) || zone_rules(canonical).is_some() || zone_rules(normalized).is_some()
}

/// Spec: ECMA-262 §21.4.1.24 SystemTimeZoneIdentifier — the host zone named
/// by `TZ` or the `/etc/localtime` link, `UTC` when the host names none.
pub(crate) fn system_time_zone() -> String {
    let from_env = std::env::var("TZ")
        .ok()
        .map(|tz| tz.strip_prefix(':').unwrap_or(&tz).to_owned());
    let from_link = || {
        let target = std::fs::read_link("/etc/localtime").ok()?;
        let text = target.to_str()?;
        text.split_once("zoneinfo/")
            .map(|(_, name)| name.to_owned())
    };
    from_env
        .filter(|name| !name.is_empty())
        .or_else(from_link)
        .and_then(|name| named_time_zone(&name))
        .filter(|(normalized, canonical, _)| zone_is_usable(normalized, canonical))
        .map_or_else(|| "UTC".to_owned(), |(_, canonical, _)| canonical)
}

/// Spec: ECMA-402 §6.5.3 AvailablePrimaryTimeZoneIdentifiers — every IANA
/// primary identifier the host can format with, plus the historical `UTC`
/// primary name.
pub(super) fn supported_time_zones() -> Vec<String> {
    use temporal_rs::TimeZone as TemporalZone;
    use temporal_rs::provider::COMPILED_TZ_PROVIDER as TEMPORAL_TZ_PROVIDER;
    let provider = &*TEMPORAL_TZ_PROVIDER;
    // Temporal equality compares primary identifiers; a name that the
    // provider resolves to another zone is a link, not an available zone.
    let is_primary = |zone: &str| {
        TemporalZone::try_from_identifier_str_with_provider(zone, provider)
            .and_then(|time_zone| time_zone.primary_identifier_with_provider(provider))
            .and_then(|primary| primary.identifier_with_provider(provider))
            .is_ok_and(|primary| primary == zone)
    };
    let parser = IanaParserExtended::new();
    let mut zones: Vec<String> = parser
        .iter_all()
        .filter(|record| record.time_zone != TimeZone::UNKNOWN)
        .filter(|record| record.canonical == record.normalized)
        .map(|record| record.canonical)
        .filter(|zone| is_primary(zone))
        // `Etc/UTC` and `Etc/GMT` are non-primary links to `UTC`.
        .filter(|zone| !matches!(*zone, "Etc/UTC" | "Etc/GMT"))
        .filter(|zone| zone_is_usable(zone, zone))
        .map(str::to_owned)
        .collect();
    zones.push("UTC".to_owned());
    zones.sort();
    zones.dedup();
    zones
}

/// The ICU4X zone and UTC offset (seconds) of `[[TimeZone]]` at epoch
/// millisecond `t` (ECMA-262 §21.4.1.21 GetNamedTimeZoneOffsetNanoseconds).
fn zone_at(time_zone: &str, t: f64) -> Result<(TimeZone, i32), String> {
    if let Some(minutes) = parse_offset_zone(time_zone) {
        // A zero offset formats through the GMT zone, whose name is CLDR's
        // zero-offset text ("GMT"); other offsets have no zone identifier and
        // use the fixed-offset name.
        if minutes == 0
            && let Some((_, _, zone)) = named_time_zone("Etc/GMT")
        {
            return Ok((zone, 0));
        }
        return Ok((TimeZone::UNKNOWN, minutes * 60));
    }
    let Some((normalized, canonical, zone)) = named_time_zone(time_zone) else {
        return Err(format!("unknown time zone {time_zone}"));
    };
    if is_utc_zone(&canonical) {
        return Ok((zone, 0));
    }
    let Some(rules) = zone_rules(&canonical).or_else(|| zone_rules(&normalized)) else {
        return Err(format!("no time zone rules are available for {time_zone}"));
    };
    Ok((zone, (rules.offset_ms(t).0 / 1000.0) as i32))
}

// ---------------------------------------------------------------------------
// Pattern model
// ---------------------------------------------------------------------------

/// One element of a CLDR date-time pattern (UTS #35 §8 Date Format Patterns).
#[derive(Clone, Debug, PartialEq, Eq)]
enum Token {
    /// A field: pattern character and repeat count.
    Field(char, usize),
    /// Literal text, kept in its quoted source form.
    Literal(String),
}

fn tokenize(pattern: &str) -> Vec<Token> {
    let mut tokens: Vec<Token> = Vec::new();
    // CLDR 42 writes a narrow no-break space before a day period (`h:mm\u{202f}a`);
    // ECMA-402 implementations emit the ordinary space ICU's pattern writer
    // produces, so the literal is normalized here rather than in the data.
    let push_literal = |tokens: &mut Vec<Token>, text: &str| {
        let text = text.replace('\u{202f}', " ");
        if let Some(Token::Literal(existing)) = tokens.last_mut() {
            existing.push_str(&text);
        } else {
            tokens.push(Token::Literal(text));
        }
    };
    let chars: Vec<char> = pattern.chars().collect();
    let mut index = 0;
    while index < chars.len() {
        let ch = chars[index];
        if ch.is_ascii_alphabetic() {
            let mut end = index;
            while end < chars.len() && chars[end] == ch {
                end += 1;
            }
            tokens.push(Token::Field(ch, end - index));
            index = end;
        } else if ch == '\'' {
            let mut end = index + 1;
            while end < chars.len() {
                if chars[end] == '\'' {
                    if chars.get(end + 1) == Some(&'\'') {
                        end += 2;
                        continue;
                    }
                    break;
                }
                end += 1;
            }
            let stop = (end + 1).min(chars.len());
            let text: String = chars[index..stop].iter().collect();
            push_literal(&mut tokens, &text);
            index = stop;
        } else {
            push_literal(&mut tokens, &ch.to_string());
            index += 1;
        }
    }
    tokens
}

fn serialize(tokens: &[Token]) -> String {
    let mut out = String::new();
    for token in tokens {
        match token {
            Token::Field(ch, count) => out.extend(std::iter::repeat_n(*ch, *count)),
            Token::Literal(text) => out.push_str(text),
        }
    }
    out
}

/// Removes every field matching `strip` together with the separator that
/// attached it to its neighbour: the following literal when the field opens
/// the pattern or sits between two literals, otherwise the preceding one.
fn strip_fields(tokens: &mut Vec<Token>, strip: &dyn Fn(char) -> bool) {
    while let Some(index) = tokens
        .iter()
        .position(|t| matches!(t, Token::Field(ch, _) if strip(*ch)))
    {
        let before = index > 0 && matches!(tokens[index - 1], Token::Literal(_));
        let after = matches!(tokens.get(index + 1), Some(Token::Literal(_)));
        if after && (index == 0 || before) {
            tokens.drain(index..=index + 1);
        } else if before {
            tokens.drain(index - 1..=index);
        } else {
            tokens.remove(index);
        }
        // Two literals that became adjacent are one separator.
        let mut merged: Vec<Token> = Vec::with_capacity(tokens.len());
        for token in tokens.drain(..) {
            match (merged.last_mut(), token) {
                (Some(Token::Literal(existing)), Token::Literal(text)) => existing.push_str(&text),
                (_, token) => merged.push(token),
            }
        }
        *tokens = merged;
    }
    // Separators never open or close a pattern; quoted words do.
    let is_separator = |token: &Token| matches!(token, Token::Literal(text) if !text.contains('\'') && text.chars().all(|c| !c.is_alphanumeric()));
    if tokens.len() > 1 && tokens.first().is_some_and(is_separator) {
        tokens.remove(0);
    }
    if tokens.len() > 1 && tokens.last().is_some_and(is_separator) {
        tokens.pop();
    }
}

fn has_field(tokens: &[Token], chars: &str) -> bool {
    tokens
        .iter()
        .any(|t| matches!(t, Token::Field(ch, _) if chars.contains(*ch)))
}

fn field_width(tokens: &[Token], chars: &str) -> Option<(char, usize)> {
    tokens.iter().find_map(|t| match t {
        Token::Field(ch, count) if chars.contains(*ch) => Some((*ch, *count)),
        _ => None,
    })
}

fn set_width(tokens: &mut [Token], chars: &str, width: usize) {
    for token in tokens {
        if let Token::Field(ch, count) = token
            && chars.contains(*ch)
        {
            *count = width;
        }
    }
}

/// The explicit format components of Table 16 (ECMA-402 §11.1.2), in table
/// order, with their permitted values.
const COMPONENTS: &[(&str, &[&str])] = &[
    ("weekday", &["narrow", "short", "long"]),
    ("era", &["narrow", "short", "long"]),
    ("year", &["2-digit", "numeric"]),
    ("month", &["2-digit", "numeric", "narrow", "short", "long"]),
    ("day", &["2-digit", "numeric"]),
    ("dayPeriod", &["narrow", "short", "long"]),
    ("hour", &["2-digit", "numeric"]),
    ("minute", &["2-digit", "numeric"]),
    ("second", &["2-digit", "numeric"]),
    ("fractionalSecondDigits", &[]),
    (
        "timeZoneName",
        &[
            "short",
            "long",
            "shortOffset",
            "longOffset",
            "shortGeneric",
            "longGeneric",
        ],
    ),
];

fn text_width(value: &str) -> usize {
    match value {
        "long" => 4,
        "narrow" => 5,
        _ => 3,
    }
}

fn numeric_width(value: &str) -> usize {
    if value == "2-digit" { 2 } else { 1 }
}

fn text_value(width: usize) -> &'static str {
    match width {
        4 => "long",
        5 => "narrow",
        _ => "short",
    }
}

fn numeric_value(width: usize) -> &'static str {
    if width == 2 { "2-digit" } else { "numeric" }
}

/// The value of each Table 16 component a pattern displays — the
/// `[[Weekday]]` … `[[TimeZoneName]]` slots of the resolved format.
fn pattern_components(tokens: &[Token]) -> Vec<(&'static str, String)> {
    let mut out = Vec::new();
    let mut put = |name: &'static str, value: &str| out.push((name, value.to_owned()));
    if let Some((_, width)) = field_width(tokens, "Eec") {
        put("weekday", text_value(width));
    }
    if let Some((_, width)) = field_width(tokens, "G") {
        put("era", text_value(width));
    }
    if let Some((ch, width)) = field_width(tokens, "yrU") {
        put(
            "year",
            if ch == 'y' {
                numeric_value(width)
            } else {
                "numeric"
            },
        );
    }
    if let Some((_, width)) = field_width(tokens, "ML") {
        put(
            "month",
            if width <= 2 {
                numeric_value(width)
            } else {
                text_value(width)
            },
        );
    }
    if let Some((_, width)) = field_width(tokens, "d") {
        put("day", numeric_value(width));
    }
    if let Some((_, width)) = field_width(tokens, "Bb") {
        put("dayPeriod", text_value(width));
    }
    if let Some((_, width)) = field_width(tokens, "hHKk") {
        put("hour", numeric_value(width));
    }
    if let Some((_, width)) = field_width(tokens, "m") {
        put("minute", numeric_value(width));
    }
    if let Some((_, width)) = field_width(tokens, "s") {
        put("second", numeric_value(width));
    }
    if let Some((_, width)) = field_width(tokens, "S") {
        put("fractionalSecondDigits", &width.to_string());
    }
    if let Some((ch, width)) = field_width(tokens, "zOv") {
        put(
            "timeZoneName",
            match (ch, width >= 4) {
                ('z', false) => "short",
                ('z', true) => "long",
                ('O', false) => "shortOffset",
                ('O', true) => "longOffset",
                (_, false) => "shortGeneric",
                (_, true) => "longGeneric",
            },
        );
    }
    out
}

// ---------------------------------------------------------------------------
// Locale data
// ---------------------------------------------------------------------------

/// The `-u-ca-` value of an ICU4X calendar kind.
fn calendar_name(kind: AnyCalendarKind) -> &'static str {
    match kind {
        AnyCalendarKind::Buddhist => "buddhist",
        AnyCalendarKind::Chinese => "chinese",
        AnyCalendarKind::Coptic => "coptic",
        AnyCalendarKind::Dangi => "dangi",
        AnyCalendarKind::Ethiopian => "ethiopic",
        AnyCalendarKind::EthiopianAmeteAlem => "ethioaa",
        AnyCalendarKind::Hebrew => "hebrew",
        AnyCalendarKind::Indian => "indian",
        AnyCalendarKind::HijriTabularTypeIIFriday => "islamic-civil",
        AnyCalendarKind::HijriTabularTypeIIThursday => "islamic-tbla",
        AnyCalendarKind::HijriUmmAlQura => "islamic-umalqura",
        AnyCalendarKind::Iso => "iso8601",
        AnyCalendarKind::Japanese => "japanese",
        AnyCalendarKind::Persian => "persian",
        AnyCalendarKind::Roc => "roc",
        _ => "gregory",
    }
}

/// The locale's preferred calendar (CLDR `calendarPreferenceData`).
pub(crate) fn default_calendar(locale: &str) -> &'static str {
    locale
        .parse::<Locale>()
        .ok()
        .and_then(|parsed| AnyCalendarKind::try_new((&parsed).into()).ok())
        .map_or("gregory", calendar_name)
}

/// The locale with the `-u-ca-`, `-nu-` and `-hc-` keywords ICU4X reads its
/// formatting preferences from.
fn preference_locale(
    data_locale: &str,
    calendar: &str,
    numbering: &str,
    hour_cycle: Option<&str>,
) -> Option<Locale> {
    let mut locale = data_locale.parse::<Locale>().ok()?;
    // ICU4X formats the ISO-8601 calendar with the Gregorian names.
    let calendar = if calendar == "iso8601" {
        "gregory"
    } else {
        calendar
    };
    tag::set_keyword(&mut locale, tag::KEY_CA, Some(calendar));
    tag::set_keyword(&mut locale, tag::KEY_NU, Some(numbering));
    // ICU4X has no `k` patterns; `h24` formats as `h23` with the hour field
    // rewritten afterwards.
    tag::set_keyword(
        &mut locale,
        tag::KEY_HC,
        hour_cycle.map(|hc| if hc == "h24" { "h23" } else { hc }),
    );
    Some(locale)
}

/// What a constructor asked ICU4X to select a pattern for.
#[derive(Default)]
struct Shape {
    length: Option<Length>,
    date: Option<DateFields>,
    time: Option<TimePrecision>,
    zone: Option<ZoneStyle>,
    era: bool,
    /// Whether the year keeps its locale-default width (`dateStyle`) rather
    /// than always showing every digit (explicit components).
    styled: bool,
}

/// The reference instant patterns are selected with; the pattern of a field
/// set does not depend on the formatted value once the year style is fixed.
fn reference_input() -> ZonedDateTime<Iso, icu_time::TimeZoneInfo<icu_time::zone::models::AtTime>> {
    let date = Date::from_rata_die(RataDie::new(UNIX_EPOCH_RATA_DIE), Iso);
    let time = Time::start_of_day();
    let zone = TimeZone::UNKNOWN
        .with_offset(Some(UtcOffset::zero()))
        .at_date_time(icu_time::DateTime { date, time });
    ZonedDateTime { date, time, zone }
}

/// The locale's CLDR pattern for `shape`, selected by ICU4X.
fn select_pattern(locale: &Locale, shape: &Shape) -> Result<Vec<Token>, String> {
    let mut builder = FieldSetBuilder::new();
    builder.length = shape.length;
    builder.date_fields = shape.date;
    builder.time_precision = shape.time;
    builder.zone_style = shape.zone;
    if matches!(
        shape.date,
        Some(DateFields::Y | DateFields::YM | DateFields::YMD | DateFields::YMDE)
    ) {
        builder.year_style = if shape.era {
            Some(YearStyle::WithEra)
        } else if shape.styled {
            None
        } else {
            Some(YearStyle::Full)
        };
    }
    let field_set = builder
        .build_composite()
        .map_err(|error| format!("unsupported date-time field set: {error}"))?;
    let formatter = DateTimeFormatter::<CompositeFieldSet>::try_new(locale.into(), field_set)
        .map_err(|error| format!("date-time pattern data is unavailable: {error}"))?;
    Ok(tokenize(
        &formatter.format(&reference_input()).pattern().to_string(),
    ))
}

/// The locale's default hour cycle (CLDR `timeData` preferred cycle), read
/// from the hour field of its time pattern.
pub(super) fn default_hour_cycle(data_locale: &str) -> &'static str {
    let shape = Shape {
        length: Some(Length::Short),
        time: Some(TimePrecision::Minute),
        ..Shape::default()
    };
    let tokens = data_locale
        .parse::<Locale>()
        .ok()
        .and_then(|locale| select_pattern(&locale, &shape).ok());
    match tokens
        .as_deref()
        .and_then(|tokens| field_width(tokens, "hHKk"))
    {
        Some(('h', _)) => "h12",
        Some(('K', _)) => "h11",
        Some(('k', _)) => "h24",
        _ => "h23",
    }
}

/// `[[LocaleData]].[[<locale>]].[[hourCycle12]]`: CLDR `timeData` lists `K`
/// (h11) ahead of `h` among the allowed 12-hour cycles only for Japan.
fn hour_cycle_12(data_locale: &str) -> &'static str {
    let japan = data_locale.parse::<Locale>().is_ok_and(|locale| {
        locale
            .id
            .region
            .map_or(locale.id.language.as_str() == "ja", |region| {
                region.as_str() == "JP"
            })
    });
    if japan || default_hour_cycle(data_locale) == "h11" {
        "h11"
    } else {
        "h12"
    }
}

/// `[[LocaleData]].[[<locale>]]` for the relevant extension keys `ca`, `hc`
/// and `nu` (ECMA-402 §11.2.3), default first.
fn locale_data(key: &str, locale: &str) -> Vec<Option<String>> {
    let with_default = |default: &str, all: &[&str]| {
        let mut list = vec![Some(default.to_owned())];
        list.extend(
            all.iter()
                .filter(|name| **name != default)
                .map(|name| Some((*name).to_owned())),
        );
        list
    };
    match key {
        "ca" => with_default(default_calendar(locale), super::CALENDARS),
        "hc" => with_default(default_hour_cycle(locale), &["h11", "h12", "h23", "h24"]),
        "nu" => numbering_system_data(locale),
        _ => Vec::new(),
    }
}

// ---------------------------------------------------------------------------
// Format resolution
// ---------------------------------------------------------------------------

/// `required` of CreateDateTimeFormat (ECMA-402 §11.1.2).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Required {
    Date,
    Time,
    Any,
}

/// `defaults` of CreateDateTimeFormat (ECMA-402 §11.1.2).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Defaults {
    Date,
    Time,
    All,
}

/// Where `CreateDateTimeFormat` takes `[[TimeZone]]` from (ECMA-402 §11.1.2
/// steps 27–33, and the Temporal integration's `ZonedDateTime` override).
pub(crate) enum ZoneRequest<'a> {
    /// The `timeZone` option, or the host zone when it is undefined.
    Option,
    /// `Temporal.ZonedDateTime.prototype.toLocaleString`: the `timeZone`
    /// option is not allowed, and the value's own zone is the format's zone.
    Instance(&'a str),
}

/// Builds the pattern for explicit format components: ICU4X selects the
/// locale pattern of the smallest semantic field set covering the request,
/// fields outside the request are dropped, and the requested widths applied.
fn component_pattern(
    locale: &Locale,
    fields: &HashMap<&'static str, String>,
    hour_cycle: &str,
    calendar: &str,
) -> Result<Vec<Token>, String> {
    let get = |name: &str| fields.get(name).map(String::as_str);
    let has = |name: &str| fields.contains_key(name);
    let mut shape = Shape::default();
    let mut dropped = String::new();
    let (era, mut year, month, day, weekday) = (
        has("era"),
        has("year"),
        has("month"),
        has("day"),
        has("weekday"),
    );
    if era && !year {
        year = true;
        dropped.push_str("yrU");
    }
    shape.era = era;
    shape.date = match (year, month, day, weekday) {
        (false, false, false, false) => None,
        (false, false, true, false) => Some(DateFields::D),
        (false, true, true, false) => Some(DateFields::MD),
        (true, true, true, false) => Some(DateFields::YMD),
        (false, false, true, true) => Some(DateFields::DE),
        (false, true, true, true) => Some(DateFields::MDE),
        (true, true, true, true) => Some(DateFields::YMDE),
        (false, false, false, true) => Some(DateFields::E),
        (false, true, false, false) => Some(DateFields::M),
        (true, true, false, false) => Some(DateFields::YM),
        (true, false, false, false) => Some(DateFields::Y),
        (true, false, true, false) => {
            dropped.push_str("ML");
            Some(DateFields::YMD)
        }
        (true, false, false, true) => {
            dropped.push_str("MLd");
            Some(DateFields::YMDE)
        }
        (false, true, false, true) => {
            dropped.push('d');
            Some(DateFields::MDE)
        }
        (true, true, false, true) => {
            dropped.push('d');
            Some(DateFields::YMDE)
        }
        (true, false, true, true) => {
            dropped.push_str("ML");
            Some(DateFields::YMDE)
        }
    };
    let (hour, minute, second) = (has("hour"), has("minute"), has("second"));
    let fraction = get("fractionalSecondDigits");
    let day_period = get("dayPeriod");
    if hour || minute || second || fraction.is_some() || day_period.is_some() {
        shape.time = Some(match fraction {
            Some("1") => TimePrecision::Subsecond(SubsecondDigits::S1),
            Some("2") => TimePrecision::Subsecond(SubsecondDigits::S2),
            Some(_) => TimePrecision::Subsecond(SubsecondDigits::S3),
            None if second => TimePrecision::Second,
            None if minute => TimePrecision::Minute,
            None => TimePrecision::Hour,
        });
        if !hour {
            dropped.push_str("hHKk");
            if day_period.is_none() {
                dropped.push_str("aBb");
            }
        }
        if !minute {
            dropped.push('m');
        }
        if !second {
            dropped.push('s');
        }
    }
    if has("timeZoneName") {
        shape.zone = Some(ZoneStyle::SpecificShort);
    }
    if shape.date.is_some() {
        shape.length = Some(match get("month") {
            Some("long") => Length::Long,
            Some("2-digit" | "numeric") => Length::Short,
            _ => Length::Medium,
        });
    } else if shape.time.is_some() {
        shape.length = Some(Length::Short);
    }
    if shape.date.is_none() && shape.time.is_none() && shape.zone.is_none() {
        return Ok(Vec::new());
    }
    // ICU4X composes a calendar-period date (month, year, year-month) with a
    // time or a zone only through a full date skeleton; the extra fields are
    // dropped after selection.
    if shape.time.is_some() || shape.zone.is_some() {
        match shape.date {
            Some(DateFields::M) => {
                shape.date = Some(DateFields::MD);
                dropped.push('d');
            }
            Some(DateFields::YM) => {
                shape.date = Some(DateFields::YMD);
                dropped.push('d');
            }
            Some(DateFields::Y) => {
                shape.date = Some(DateFields::YMD);
                dropped.push_str("Md");
            }
            _ => {}
        }
    }
    let mut tokens = select_pattern(locale, &shape)?;
    if !dropped.is_empty() {
        strip_fields(&mut tokens, &|ch| dropped.contains(ch));
    }
    // Apply the requested widths (Table 16 values to UTS #35 field lengths).
    if let Some(value) = get("weekday") {
        set_width(&mut tokens, "Eec", text_width(value));
    }
    if let Some(value) = get("era") {
        set_width(&mut tokens, "G", text_width(value));
    }
    if let Some(value) = get("year") {
        set_width(&mut tokens, "y", numeric_width(value));
    }
    if let Some(value) = get("month") {
        let width = match value {
            "numeric" => 1,
            "2-digit" => 2,
            other => text_width(other),
        };
        // The Hebrew calendar has no numeric months: CLDR always spells the
        // month name, so a numeric request must not downgrade the field.
        let textual = field_width(&tokens, "ML").is_some_and(|(_, width)| width >= 3);
        if !(textual && calendar == "hebrew" && width <= 2) {
            set_width(&mut tokens, "ML", width);
        }
    }
    if let Some(value) = get("day") {
        set_width(&mut tokens, "d", numeric_width(value));
    }
    if let Some(value) = get("hour") {
        // UTS #35 gives the 24-hour cycles a two-digit hour; the h11 and h12
        // cycles keep the requested width.
        let width = match hour_cycle {
            "h23" | "h24" => 2,
            _ => numeric_width(value),
        };
        set_width(&mut tokens, "hHKk", width);
    }
    // CLDR keeps minutes and seconds two-digit after a larger field.
    if let Some(value) = get("minute")
        && !hour
        && !second
    {
        set_width(&mut tokens, "m", numeric_width(value));
    }
    if let Some(value) = get("second")
        && !hour
        && !minute
    {
        set_width(&mut tokens, "s", numeric_width(value));
    }
    if let Some(value) = day_period {
        let width = match value {
            "long" => 4,
            "narrow" => 5,
            _ => 1,
        };
        for token in &mut tokens {
            if matches!(token, Token::Field('a' | 'b' | 'B', _)) {
                *token = Token::Field('B', width);
            }
        }
    }
    if let Some(value) = get("timeZoneName") {
        let (symbol, width) = match value {
            "long" => ('z', 4),
            "shortOffset" => ('O', 1),
            "longOffset" => ('O', 4),
            "shortGeneric" => ('v', 1),
            "longGeneric" => ('v', 4),
            _ => ('z', 1),
        };
        for token in &mut tokens {
            if matches!(token, Token::Field('z' | 'O' | 'v' | 'V', _)) {
                *token = Token::Field(symbol, width);
            }
        }
    }
    Ok(tokens)
}

/// Builds the pattern for `dateStyle`/`timeStyle` (ECMA-402 §11.1.2 step 37,
/// DateTimeStyleFormat) from the locale's CLDR length patterns.
fn style_pattern(
    locale: &Locale,
    date_style: Option<&str>,
    time_style: Option<&str>,
) -> Result<Vec<Token>, String> {
    let mut shape = Shape {
        styled: true,
        ..Shape::default()
    };
    if let Some(style) = date_style {
        shape.date = Some(if style == "full" {
            DateFields::YMDE
        } else {
            DateFields::YMD
        });
        shape.length = Some(match style {
            "full" | "long" => Length::Long,
            "medium" => Length::Medium,
            _ => Length::Short,
        });
    }
    if let Some(style) = time_style {
        shape.time = Some(if style == "short" {
            TimePrecision::Minute
        } else {
            TimePrecision::Second
        });
        shape.zone = match style {
            "full" => Some(ZoneStyle::SpecificLong),
            "long" => Some(ZoneStyle::SpecificShort),
            _ => None,
        };
        if shape.length.is_none() {
            shape.length = Some(Length::Medium);
        }
    }
    select_pattern(locale, &shape)
}

/// Builds the pattern of a resolved format: the CLDR pattern of `fields` (or
/// of `date_style`/`time_style`), narrowed to the requested widths and hour
/// cycle.
fn resolve_pattern(
    data_locale: &str,
    calendar: &str,
    numbering: &str,
    hour_cycle: &str,
    fields: &HashMap<&'static str, String>,
    date_style: Option<&str>,
    time_style: Option<&str>,
) -> Result<Vec<Token>, String> {
    let styled = date_style.is_some() || time_style.is_some();
    // A day period without an hour is selected through the 12-hour pattern.
    let selection_cycle =
        if !styled && fields.contains_key("dayPeriod") && !fields.contains_key("hour") {
            "h12"
        } else {
            hour_cycle
        };
    let Some(locale) = preference_locale(data_locale, calendar, numbering, Some(selection_cycle))
    else {
        return Err("resolved Intl locale is not a valid language tag".to_owned());
    };
    let built = if styled {
        style_pattern(&locale, date_style, time_style)
    } else {
        component_pattern(&locale, fields, hour_cycle, calendar)
    };
    let mut tokens = built?;
    // The lunisolar calendars have no eras; their patterns carry none.
    if matches!(calendar, "chinese" | "dangi") {
        strip_fields(&mut tokens, &|ch| ch == 'G');
    }
    // CLDR pads some CJK day fields with a long run; ECMA-402 knows only
    // `numeric` and `2-digit`.
    for token in &mut tokens {
        if let Token::Field('d' | 'y', count) = token
            && *count > 2
        {
            *count = 1;
        }
    }
    let symbol = match hour_cycle {
        "h11" => 'K',
        "h12" => 'h',
        "h24" => 'k',
        _ => 'H',
    };
    for token in &mut tokens {
        if let Token::Field(ch @ ('h' | 'H' | 'K' | 'k'), _) = token {
            *ch = symbol;
        }
    }
    Ok(tokens)
}

/// The format options a Temporal value type formats with.
struct Amended {
    fields: HashMap<&'static str, String>,
    date_style: Option<String>,
    time_style: Option<String>,
}

fn has_date_options(fields: &HashMap<&'static str, String>, date_style: Option<&str>) -> bool {
    date_style.is_some()
        || ["weekday", "year", "month", "day"]
            .iter()
            .any(|name| fields.contains_key(name))
}

fn has_time_options(fields: &HashMap<&'static str, String>, time_style: Option<&str>) -> bool {
    time_style.is_some()
        || [
            "hour",
            "minute",
            "second",
            "dayPeriod",
            "fractionalSecondDigits",
        ]
        .iter()
        .any(|name| fields.contains_key(name))
}

fn with_default(fields: &mut HashMap<&'static str, String>, names: &[&'static str], value: &str) {
    for name in names {
        fields.insert(name, value.to_owned());
    }
}

/// The Temporal bridge's per-type option amendment: a copy of the explicitly
/// requested components with the fields a value type cannot supply removed,
/// and the default numeric fields added when the request named none. `None` is
/// the TypeError outcome of the amendment.
fn amended_format(
    explicit: &HashMap<&'static str, String>,
    date_style: Option<&str>,
    time_style: Option<&str>,
    kind: Class,
) -> Option<Amended> {
    let any = has_date_options(explicit, date_style) || has_time_options(explicit, time_style);
    let mut fields = explicit.clone();
    let mut date_style = date_style.map(str::to_owned);
    let mut time_style = time_style.map(str::to_owned);
    let remove = |fields: &mut HashMap<&'static str, String>, names: &[&'static str]| {
        for name in names {
            fields.remove(name);
        }
    };
    match kind {
        Class::PlainTime => {
            remove(
                &mut fields,
                &["era", "year", "month", "day", "weekday", "timeZoneName"],
            );
            date_style = None;
            if matches!(time_style.as_deref(), Some("long" | "full")) {
                time_style = None;
                for (name, value) in [
                    ("hour", "numeric"),
                    ("minute", "2-digit"),
                    ("second", "2-digit"),
                ] {
                    fields.insert(name, value.to_owned());
                }
            }
            if !has_time_options(&fields, time_style.as_deref()) {
                if any {
                    return None;
                }
                with_default(&mut fields, &["hour", "minute", "second"], "numeric");
            }
        }
        Class::PlainDate => {
            remove(
                &mut fields,
                &["hour", "minute", "second", "dayPeriod", "timeZoneName"],
            );
            time_style = None;
            if !has_date_options(&fields, date_style.as_deref()) {
                if any {
                    return None;
                }
                with_default(&mut fields, &["year", "month", "day"], "numeric");
            }
        }
        Class::PlainYearMonth => {
            remove(
                &mut fields,
                &[
                    "day",
                    "hour",
                    "minute",
                    "second",
                    "weekday",
                    "dayPeriod",
                    "timeZoneName",
                ],
            );
            time_style = None;
            if let Some(style) = date_style.take() {
                let (year, month) = match style.as_str() {
                    "short" => ("2-digit", "numeric"),
                    "medium" => ("numeric", "short"),
                    _ => ("numeric", "long"),
                };
                fields.insert("year", year.to_owned());
                fields.insert("month", month.to_owned());
            }
            if !fields.contains_key("year") && !fields.contains_key("month") {
                if any {
                    return None;
                }
                fields.insert("year", "numeric".to_owned());
                fields.insert("month", "numeric".to_owned());
            }
        }
        Class::PlainMonthDay => {
            remove(
                &mut fields,
                &[
                    "era",
                    "year",
                    "hour",
                    "minute",
                    "second",
                    "weekday",
                    "dayPeriod",
                    "timeZoneName",
                ],
            );
            time_style = None;
            if let Some(style) = date_style.take() {
                let month = match style.as_str() {
                    "short" => "numeric",
                    "medium" => "short",
                    _ => "long",
                };
                fields.insert("month", month.to_owned());
                fields.insert("day", "numeric".to_owned());
            }
            if !fields.contains_key("month") && !fields.contains_key("day") {
                if any {
                    return None;
                }
                fields.insert("month", "numeric".to_owned());
                fields.insert("day", "numeric".to_owned());
            }
        }
        Class::PlainDateTime => {
            fields.remove("timeZoneName");
            if matches!(time_style.as_deref(), Some("long" | "full")) {
                time_style = None;
                for (name, value) in [
                    ("hour", "numeric"),
                    ("minute", "2-digit"),
                    ("second", "2-digit"),
                ] {
                    fields.insert(name, value.to_owned());
                }
                if let Some(style) = date_style.take() {
                    let (year, month, day, weekday) = match style.as_str() {
                        "short" => ("numeric", "numeric", "numeric", None),
                        "medium" => ("numeric", "short", "numeric", None),
                        "long" => ("numeric", "long", "numeric", None),
                        _ => ("numeric", "long", "numeric", Some("long")),
                    };
                    fields.insert("year", year.to_owned());
                    fields.insert("month", month.to_owned());
                    fields.insert("day", day.to_owned());
                    if let Some(weekday) = weekday {
                        fields.insert("weekday", weekday.to_owned());
                    }
                }
            }
            if !has_time_options(&fields, time_style.as_deref())
                && !has_date_options(&fields, date_style.as_deref())
            {
                if any {
                    return None;
                }
                with_default(&mut fields, &["year", "month", "day"], "numeric");
                with_default(&mut fields, &["hour", "minute", "second"], "numeric");
            }
        }
        Class::ZonedDateTime => {
            // A zoned value names its own zone, so the default format carries
            // a short time-zone name (ECMA-402 Temporal integration).
            if !has_time_options(&fields, time_style.as_deref())
                && !has_date_options(&fields, date_style.as_deref())
            {
                with_default(&mut fields, &["year", "month", "day"], "numeric");
                with_default(&mut fields, &["hour", "minute", "second"], "numeric");
                fields
                    .entry("timeZoneName")
                    .or_insert_with(|| "short".to_owned());
            }
        }
        _ => {
            // Instant.
            if !has_time_options(&fields, time_style.as_deref())
                && !has_date_options(&fields, date_style.as_deref())
            {
                with_default(&mut fields, &["year", "month", "day"], "numeric");
                with_default(&mut fields, &["hour", "minute", "second"], "numeric");
            }
        }
    }
    Some(Amended {
        fields,
        date_style,
        time_style,
    })
}

/// Spec: ECMA-402 §11.1.2 CreateDateTimeFormat, steps 2–52 (the object is
/// allocated by the caller).
pub(crate) fn initialize<'gc>(
    vm: &mut Interp<'gc>,
    locales: Val<'gc>,
    options: Val<'gc>,
    required: Required,
    defaults: Defaults,
    zone: ZoneRequest<'_>,
) -> Result<Slots, Fail<'gc>> {
    let requested = canonicalize_locale_list(vm, locales)?;
    let options = coerce_options_to_object(vm, options)?;
    get_locale_matcher(vm, options)?;
    let calendar = get_string_option(vm, options, "calendar", &[])?;
    if let Some(text) = &calendar
        && !tag::is_unicode_type(text)
    {
        return Err(vm.range_error(&format!("invalid calendar: {text}")));
    }
    let numbering_system = numbering_system_option(vm, options)?;
    let hour12 = get_bool_option(vm, options, "hour12")?;
    let mut hour_cycle =
        get_string_option(vm, options, "hourCycle", &["h11", "h12", "h23", "h24"])?;
    if hour12.is_some() {
        hour_cycle = None;
    }
    let resolved = resolve_locale(
        &requested,
        &[
            ("ca", calendar),
            ("hc", hour_cycle),
            ("nu", numbering_system),
        ],
        &["ca", "hc", "nu"],
        &locale_data,
    );
    // Steps 27–33: the time zone.
    let zone_value = option_value(vm, options, "timeZone")?;
    let time_zone = match zone {
        ZoneRequest::Option => {
            if vm.is_undefined(zone_value) {
                system_time_zone()
            } else {
                time_zone_from_option(vm, zone_value)?
            }
        }
        ZoneRequest::Instance(zone) => {
            if !vm.is_undefined(zone_value) {
                return Err(vm.type_error(
                    "timeZone is not allowed for Temporal.ZonedDateTime.toLocaleString",
                ));
            }
            zone.to_owned()
        }
    };
    // Steps 36–37: Table 16 components, in table order.
    let mut fields: HashMap<&'static str, String> = HashMap::new();
    let mut has_explicit = false;
    for (name, allowed) in COMPONENTS {
        let value = if *name == "fractionalSecondDigits" {
            get_number_option(vm, options, name, 1.0, 3.0, None)?.map(|digits| format!("{digits}"))
        } else {
            get_string_option(vm, options, name, allowed)?
        };
        if let Some(value) = value {
            has_explicit = true;
            fields.insert(name, value);
        }
    }
    get_string_option(vm, options, "formatMatcher", &["basic", "best fit"])?;
    let date_style = get_string_option(
        vm,
        options,
        "dateStyle",
        &["full", "long", "medium", "short"],
    )?;
    let time_style = get_string_option(
        vm,
        options,
        "timeStyle",
        &["full", "long", "medium", "short"],
    )?;
    let explicit = fields.clone();
    let styled = date_style.is_some() || time_style.is_some();
    if styled {
        // Step 43.
        if has_explicit {
            return Err(vm.type_error(
                "dateStyle and timeStyle cannot be combined with explicit format components",
            ));
        }
        if required == Required::Date && time_style.is_some() {
            return Err(vm.type_error("timeStyle is not allowed for a date-only format"));
        }
        if required == Required::Time && date_style.is_some() {
            return Err(vm.type_error("dateStyle is not allowed for a time-only format"));
        }
    } else {
        // Step 44: apply `defaults` when no `required` component was given.
        let mut need_defaults = true;
        if matches!(required, Required::Date | Required::Any)
            && ["weekday", "year", "month", "day"]
                .iter()
                .any(|name| fields.contains_key(name))
        {
            need_defaults = false;
        }
        if matches!(required, Required::Time | Required::Any)
            && [
                "dayPeriod",
                "hour",
                "minute",
                "second",
                "fractionalSecondDigits",
            ]
            .iter()
            .any(|name| fields.contains_key(name))
        {
            need_defaults = false;
        }
        if need_defaults && matches!(defaults, Defaults::Date | Defaults::All) {
            for name in ["year", "month", "day"] {
                fields.insert(name, "numeric".to_owned());
            }
        }
        if need_defaults && matches!(defaults, Defaults::Time | Defaults::All) {
            for name in ["hour", "minute", "second"] {
                fields.insert(name, "numeric".to_owned());
            }
        }
    }
    // Steps 38–41 and 46–50: the hour cycle of the format.
    let locale_cycle = resolved.value("hc").unwrap_or("h23").to_owned();
    let hour_cycle = match hour12 {
        Some(true) => hour_cycle_12(&resolved.data_locale).to_owned(),
        Some(false) => "h23".to_owned(),
        None => locale_cycle,
    };
    let calendar = resolved.value("ca").unwrap_or("gregory").to_owned();
    let numbering = resolved.value("nu").unwrap_or("latn").to_owned();
    let tokens = resolve_pattern(
        &resolved.data_locale,
        &calendar,
        &numbering,
        &hour_cycle,
        &fields,
        date_style.as_deref(),
        time_style.as_deref(),
    )
    .map_err(crate::exec::host)?;
    let mut slots = Slots::new();
    let mut put = |key: &str, value: &str| {
        slots.insert(key.to_owned(), value.to_owned());
    };
    // Step 15.a: `hour12` nulls the hour-cycle request, so an `hc` keyword
    // is not part of the resolved locale.
    let mut resolved_locale = resolved.locale.clone();
    if hour12.is_some()
        && let Ok(mut parsed) = resolved_locale.parse::<Locale>()
    {
        tag::set_keyword(&mut parsed, tag::KEY_HC, None);
        resolved_locale = parsed.to_string();
    }
    put("locale", &resolved_locale);
    put("dataLocale", &resolved.data_locale);
    put("calendar", &calendar);
    put("numberingSystem", &numbering);
    put("timeZone", &time_zone);
    if has_field(&tokens, "hHKk") {
        put("hourCycle", &hour_cycle);
    }
    put("pattern", &serialize(&tokens));
    if let Some(style) = &date_style {
        put("dateStyle", style);
    }
    if let Some(style) = &time_style {
        put("timeStyle", style);
    }
    // The Temporal bridge formats each Temporal type with its own amended
    // copy of the user's options. A type the request cannot express is an
    // error at format time (ECMA-402 Temporal integration).
    for kind in [
        Class::PlainDate,
        Class::PlainTime,
        Class::PlainDateTime,
        Class::PlainYearMonth,
        Class::PlainMonthDay,
        Class::Instant,
        Class::ZonedDateTime,
    ] {
        let name = kind.name();
        let Some(amended) = amended_format(
            &explicit,
            date_style.as_deref(),
            time_style.as_deref(),
            kind,
        ) else {
            put(&format!("temporal.{name}.error"), "type");
            continue;
        };
        let tokens = resolve_pattern(
            &resolved.data_locale,
            &calendar,
            &numbering,
            &hour_cycle,
            &amended.fields,
            amended.date_style.as_deref(),
            amended.time_style.as_deref(),
        )
        .map_err(crate::exec::host)?;
        put(&format!("temporal.{name}.pattern"), &serialize(&tokens));
    }
    Ok(slots)
}

// ---------------------------------------------------------------------------
// Formatting
// ---------------------------------------------------------------------------

/// A `fmt::Write` sink recording the span of every ICU4X part.
#[derive(Default)]
struct Sink {
    text: String,
    spans: Vec<(usize, usize, &'static str)>,
}

impl std::fmt::Write for Sink {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        self.text.push_str(s);
        Ok(())
    }
}

impl writeable::PartsWrite for Sink {
    type SubPartsWrite = Self;

    fn with_part(
        &mut self,
        part: writeable::Part,
        mut f: impl FnMut(&mut Self::SubPartsWrite) -> std::fmt::Result,
    ) -> std::fmt::Result {
        let start = self.text.len();
        f(self)?;
        self.spans.push((start, self.text.len(), part.value));
        Ok(())
    }
}

/// Formats `$input` (ISO date, time, zone) with `$pattern` in the calendar
/// `$calendar` of type `$ty`, loading the names the pattern needs.
macro_rules! format_in {
    ($ty:ty, $calendar:expr, $locale:expr, $pattern:expr, $date:expr, $time:expr, $zone:expr) => {{
        let mut sink = Sink::default();
        FixedCalendarDateTimeNames::<$ty, CompositeFieldSet>::try_new($locale.into())
            .map_err(|error| format!("date-time names are unavailable: {error}"))
            .and_then(|mut names| {
                let input = ZonedDateTime {
                    date: $date.to_calendar($calendar),
                    time: $time,
                    zone: $zone,
                };
                let formatter = names
                    .include_for_pattern($pattern)
                    .map_err(|error| format!("date-time names are unavailable: {error}"))?;
                match formatter.format(&input).try_write_to_parts(&mut sink) {
                    Ok(Ok(())) => Ok(sink),
                    Ok(Err(error)) => Err(format!("date-time formatting failed: {error:?}")),
                    Err(_) => Err("date-time formatting failed".to_owned()),
                }
            })
    }};
}

/// Spec: ECMA-402 §11.5.5 FormatDateTimePattern / §11.5.6
/// PartitionDateTimePattern — formats the time value `t` (already clipped).
/// `temporal` overrides the pattern and forces UTC for a Temporal plain value,
/// whose amended format has no time-zone conversion.
pub(crate) fn format_parts(
    slots: &Slots,
    t: f64,
    temporal: Option<(&str, bool)>,
) -> Result<Vec<FPart>, String> {
    let plain = temporal.is_some_and(|(_, plain)| plain);
    let (zone, offset_seconds) = if plain {
        (TimeZone::UNKNOWN, 0)
    } else {
        zone_at(slot(slots, "timeZone"), t)?
    };
    let local = t as i64 + i64::from(offset_seconds) * 1000;
    let date = Date::from_rata_die(
        RataDie::new(UNIX_EPOCH_RATA_DIE + local.div_euclid(MS_PER_DAY)),
        Iso,
    );
    let of_day = local.rem_euclid(MS_PER_DAY);
    let time = Time::try_new(
        (of_day / 3_600_000) as u8,
        (of_day % 3_600_000 / 60_000) as u8,
        (of_day % 60_000 / 1000) as u8,
        (of_day % 1000) as u32 * 1_000_000,
    )
    .map_err(|_| "time of day is out of range".to_owned())?;
    let offset = UtcOffset::try_from_seconds(offset_seconds)
        .map_err(|_| "UTC offset is out of range".to_owned())?;
    let zone = zone
        .with_offset(Some(offset))
        .at_date_time(icu_time::DateTime { date, time });
    let calendar = slot(slots, "calendar");
    let Some(locale) = preference_locale(
        slot(slots, "dataLocale"),
        calendar,
        slot(slots, "numberingSystem"),
        None,
    ) else {
        return Err("resolved Intl locale is not a valid language tag".to_owned());
    };
    // ICU4X formats no `k` field: an `h24` pattern is formatted as `h23`
    // and midnight's hour replaced by the locale's digits for 24.
    let source = temporal.map_or_else(|| slot(slots, "pattern"), |(pattern, _)| pattern);
    let mut tokens = tokenize(source);
    // ICU4X's pattern formatter renders the flexible day period `B` with the
    // AM/PM names; ECMA-402 exposes the locale's flexible names, which the
    // day-period data carries even though the fieldset API does not use them.
    let flexible_width = field_width(&tokens, "B").map(|(_, width)| width);
    let midnight_as_24 = has_field(&tokens, "k") && of_day < 3_600_000;
    for token in &mut tokens {
        if let Token::Field(ch @ 'k', _) = token {
            *ch = 'H';
        }
    }
    let parse = |text: &str| {
        text.parse::<DateTimePattern>()
            .map_err(|error| format!("invalid date-time pattern: {error:?}"))
    };
    let pattern = parse(&serialize(&tokens))?;
    let locale = &locale;
    if midnight_as_24 {
        let minute_24 =
            Time::try_new(0, 24, 0, 0).map_err(|_| "time of day is out of range".to_owned())?;
        let minute_pattern = parse("m")?;
        let digits = format_in!(
            Gregorian,
            Gregorian,
            locale,
            &minute_pattern,
            date,
            minute_24,
            zone
        )?
        .text;
        let mut parts = format_calendar(calendar, locale, &pattern, date, time, zone)?;
        for part in &mut parts {
            if part.kind == "hour" {
                part.text.clone_from(&digits);
            }
        }
        apply_fraction_separator(&mut parts, slots, &tokens);
        apply_flexible_day_period(&mut parts, flexible_width, locale, time.hour);
        return Ok(parts);
    }
    let mut parts = format_calendar(calendar, locale, &pattern, date, time, zone)?;
    apply_fraction_separator(&mut parts, slots, &tokens);
    apply_flexible_day_period(&mut parts, flexible_width, locale, time.hour);
    Ok(parts)
}

/// Replaces the AM/PM text ICU4X produces for a `B` pattern field with the
/// locale's flexible day-period name: ICU4X's day-period data when it carries
/// one, else the CLDR supplement (ICU4X omits flexible names for locales whose
/// CLDR skeletons do not use `B`, English among them).
fn apply_flexible_day_period(
    parts: &mut [FPart],
    width: Option<usize>,
    locale: &Locale,
    hour: icu_time::Hour,
) {
    let Some(width) = width else { return };
    let Some(name) = flexible_day_period(locale, width, hour)
        .or_else(|| super::cldr49::day_period(locale, width, u8::from(hour)).map(str::to_owned))
    else {
        return;
    };
    for part in parts {
        if part.kind == "dayPeriod" {
            part.text.clone_from(&name);
        }
    }
}

/// Replaces the `.` ICU4X writes for a `ss.SSS` fraction with the locale's
/// decimal separator. The pattern itself keeps `.`: ICU4X only parses the
/// fraction field after a period.
fn apply_fraction_separator(parts: &mut [FPart], slots: &Slots, tokens: &[Token]) {
    if !has_field(tokens, "S") {
        return;
    }
    let separator =
        super::number::decimal_separator(slot(slots, "dataLocale"), slot(slots, "numberingSystem"));
    if separator == "." {
        return;
    }
    for index in 0..parts.len() {
        if parts[index].kind == "fractionalSecond"
            && let Some(before) = index.checked_sub(1).and_then(|at| parts.get_mut(at))
            && before.kind == "literal"
            && let Some(prefix) = before.text.strip_suffix('.').map(str::to_owned)
        {
            before.text = format!("{prefix}{separator}");
        }
    }
}

/// The flexible day-period name for `hour`, loading the day-period names and
/// rules of the locale at the requested UTS #35 field length.
fn flexible_day_period(locale: &Locale, width: usize, hour: icu_time::Hour) -> Option<String> {
    use icu_datetime::provider::day_periods::DayPeriodRules;
    use icu_datetime::provider::names::DayPeriodNamesV1;
    use icu_provider::{DataIdentifierBorrowed, DataMarkerAttributes, DataProvider, DataRequest};

    // ICU4X stores day-period names by UTS #35 length: `a` abbreviated (3),
    // `aaaa` wide (5), `aaaaa` narrow (4) in marker-attribute spelling.
    let attribute = match width {
        4 => "5",
        5 => "4",
        _ => "3",
    };
    let attributes = DataMarkerAttributes::from_str_or_panic(attribute);
    let data_locale: icu_provider::DataLocale = locale.into();
    let request = DataRequest {
        id: DataIdentifierBorrowed::for_marker_attributes_and_locale(attributes, &data_locale),
        ..Default::default()
    };
    let response: icu_provider::DataResponse<DayPeriodNamesV1> =
        icu_datetime::provider::Baked.load(request).ok()?;
    let names = response.payload.get();
    let (rules, first) = names.names.get(4)?.split_at_checked(4)?;
    let rules = DayPeriodRules::decode_from_str(rules)?;
    let offset = rules.name_offset(hour);
    if offset == 0 {
        Some(first.to_owned())
    } else {
        names.names.get(4 + offset).map(str::to_owned)
    }
}

/// Formats in the calendar named by `[[Calendar]]`; ICU4X's pattern API is
/// typed by calendar, so each supported calendar is its own instantiation.
fn format_calendar(
    calendar: &str,
    locale: &Locale,
    pattern: &DateTimePattern,
    date: Date<Iso>,
    time: Time,
    zone: icu_time::TimeZoneInfo<icu_time::zone::models::AtTime>,
) -> Result<Vec<FPart>, String> {
    let sink = match calendar {
        "buddhist" => format_in!(Buddhist, Buddhist, locale, pattern, date, time, zone),
        "chinese" => format_in!(
            ChineseTraditional,
            ChineseTraditional::new(),
            locale,
            pattern,
            date,
            time,
            zone
        ),
        "coptic" => format_in!(Coptic, Coptic, locale, pattern, date, time, zone),
        "dangi" => format_in!(
            KoreanTraditional,
            KoreanTraditional::new(),
            locale,
            pattern,
            date,
            time,
            zone
        ),
        "ethiopic" => format_in!(
            Ethiopian,
            Ethiopian::new(),
            locale,
            pattern,
            date,
            time,
            zone
        ),
        "ethioaa" => format_in!(
            Ethiopian,
            Ethiopian::new_with_era_style(EthiopianEraStyle::AmeteAlem),
            locale,
            pattern,
            date,
            time,
            zone
        ),
        "hebrew" => format_in!(Hebrew, Hebrew, locale, pattern, date, time, zone),
        "indian" => format_in!(Indian, Indian, locale, pattern, date, time, zone),
        "islamic-civil" => format_in!(
            Hijri<hijri::TabularAlgorithm>,
            Hijri::new_tabular(
                hijri::TabularAlgorithmLeapYears::TypeII,
                hijri::TabularAlgorithmEpoch::Friday
            ),
            locale,
            pattern,
            date,
            time,
            zone
        ),
        "islamic-tbla" => format_in!(
            Hijri<hijri::TabularAlgorithm>,
            Hijri::new_tabular(
                hijri::TabularAlgorithmLeapYears::TypeII,
                hijri::TabularAlgorithmEpoch::Thursday
            ),
            locale,
            pattern,
            date,
            time,
            zone
        ),
        "islamic-umalqura" => {
            format_in!(
                Hijri<hijri::UmmAlQura>,
                Hijri::new_umm_al_qura(),
                locale,
                pattern,
                date,
                time,
                zone
            )
        }
        "japanese" => format_in!(Japanese, Japanese::new(), locale, pattern, date, time, zone),
        "persian" => format_in!(Persian, Persian, locale, pattern, date, time, zone),
        "roc" => format_in!(Roc, Roc, locale, pattern, date, time, zone),
        _ => format_in!(Gregorian, Gregorian, locale, pattern, date, time, zone),
    }?;
    Ok(parts_from_spans(&sink))
}

/// Maps ICU4X's nested part spans onto the flat ECMA-402 part list
/// (Table 17: literal, era, year, relatedYear, yearName, month, day,
/// weekday, dayPeriod, hour, minute, second, fractionalSecond,
/// timeZoneName).
fn parts_from_spans(sink: &Sink) -> Vec<FPart> {
    const FIELD_PARTS: &[&str] = &[
        "era",
        "year",
        "relatedYear",
        "yearName",
        "month",
        "day",
        "weekday",
        "dayPeriod",
        "hour",
        "minute",
        "second",
        "timeZoneName",
    ];
    let ranges: Vec<(usize, usize, &'static str)> = sink
        .spans
        .iter()
        .filter(|(_, _, kind)| matches!(*kind, "startRange" | "endRange"))
        .copied()
        .collect();
    let source_at = |position: usize| {
        ranges
            .iter()
            .find(|(start, end, _)| *start <= position && position < *end)
            .map(|(_, _, kind)| *kind)
            .or_else(|| (!ranges.is_empty()).then_some("shared"))
    };
    let mut fields: Vec<(usize, usize, &'static str)> = Vec::new();
    for (start, end, kind) in &sink.spans {
        if let Some(name) = FIELD_PARTS.iter().find(|name| *name == kind) {
            if *name == "second" {
                // `ss.SSS` is one ICU4X part: integer, decimal, fraction.
                let inner = |wanted: &str| {
                    sink.spans
                        .iter()
                        .find(|(s, e, k)| *k == wanted && s >= start && e <= end)
                        .map(|(s, e, _)| (*s, *e))
                };
                if let (Some(integer), Some(fraction)) = (inner("integer"), inner("fraction")) {
                    if integer.1 > integer.0 {
                        fields.push((integer.0, integer.1, "second"));
                    }
                    fields.push((fraction.0, fraction.1, "fractionalSecond"));
                    continue;
                }
            }
            fields.push((*start, *end, name));
        }
    }
    fields.sort_by_key(|(start, _, _)| *start);
    let mut parts = Vec::new();
    let mut at = 0;
    for (start, end, kind) in fields {
        if start > at {
            push_literal(&mut parts, sink, &ranges, at, start, &source_at);
        }
        if end > start {
            let mut part = FPart::new(kind, &sink.text[start..end]);
            part.source = source_at(start.midpoint(end));
            parts.push(part);
        }
        at = end.max(at);
    }
    if at < sink.text.len() {
        push_literal(&mut parts, sink, &ranges, at, sink.text.len(), &source_at);
    }
    if ranges.is_empty() {
        return parts;
    }
    // ICU4X tags a whole interval side as start/end, including the fields the
    // CLDR interval pattern shows only once. A field kind that occurs once in
    // the interval output is shared, and a literal that adjoins a shared field
    // (or lies outside the interval placeholders) is shared too.
    let mut counts: std::collections::HashMap<&'static str, usize> =
        std::collections::HashMap::new();
    for part in &parts {
        if part.kind != "literal" {
            *counts.entry(part.kind).or_default() += 1;
        }
    }
    let shared_field = |kind: &str| kind != "literal" && counts.get(kind) == Some(&1);
    let count = parts.len();
    for index in 0..count {
        if parts[index].kind != "literal" {
            if shared_field(parts[index].kind) {
                parts[index].source = Some("shared");
            }
            continue;
        }
        let next_field = parts
            .iter()
            .skip(index + 1)
            .find(|part| part.kind != "literal")
            .map(|part| part.kind);
        let previous_field = parts[..index]
            .iter()
            .rev()
            .find(|part| part.kind != "literal")
            .map(|part| part.kind);
        let adjoins_shared =
            previous_field.is_some_and(shared_field) || next_field.is_some_and(shared_field);
        if adjoins_shared {
            parts[index].source = Some("shared");
        }
    }
    parts
}

/// Appends the literal run `from..to`, split at interval-part boundaries so
/// each run carries the `shared`/`startRange`/`endRange` source of the
/// interval pattern that produced it.
fn push_literal(
    parts: &mut Vec<FPart>,
    sink: &Sink,
    ranges: &[(usize, usize, &'static str)],
    from: usize,
    to: usize,
    source_at: &dyn Fn(usize) -> Option<&'static str>,
) {
    if ranges.is_empty() {
        parts.push(FPart::new("literal", &sink.text[from..to]));
        return;
    }
    let mut cuts = vec![from, to];
    for (start, end, _) in ranges {
        for cut in [*start, *end] {
            if cut > from && cut < to {
                cuts.push(cut);
            }
        }
    }
    cuts.sort_unstable();
    cuts.dedup();
    for window in cuts.windows(2) {
        let (start, end) = (window[0], window[1]);
        if end <= start {
            continue;
        }
        let mut part = FPart::new("literal", &sink.text[start..end]);
        part.source = source_at(start.midpoint(end));
        parts.push(part);
    }
}

/// The pattern override and plain flag of a prepared Temporal argument.
fn temporal_source(view: Option<&(String, bool)>) -> Option<(&str, bool)> {
    view.map(|(pattern, plain)| (pattern.as_str(), *plain))
}

/// The fields and widths a resolved pattern displays, as far as ICU4X's
/// typed range formatters can express them.
struct RangeSpec {
    date: Option<DateFields>,
    length: Length,
    year_style: Option<YearStyle>,
    time: Option<TimePrecision>,
}

/// Derives the field set of a resolved pattern, so the interval-pattern
/// engine formats the same fields. Zone names and field combinations the
/// typed field sets cannot express return `None` and keep the fallback range
/// pattern.
fn range_spec(tokens: &[Token]) -> Option<RangeSpec> {
    if has_field(tokens, "zOv") {
        return None;
    }
    let weekday = has_field(tokens, "Eec");
    let year = has_field(tokens, "yUr");
    let month = has_field(tokens, "ML");
    let day = has_field(tokens, "d");
    let date = match (year, month, day, weekday) {
        (false, false, false, false) => None,
        (false, false, true, false) => Some(DateFields::D),
        (false, true, true, false) => Some(DateFields::MD),
        (true, true, true, false) => Some(DateFields::YMD),
        (false, false, true, true) => Some(DateFields::DE),
        (false, true, true, true) => Some(DateFields::MDE),
        (true, true, true, true) => Some(DateFields::YMDE),
        (false, false, false, true) => Some(DateFields::E),
        (false, true, false, false) => Some(DateFields::M),
        (true, true, false, false) => Some(DateFields::YM),
        (true, false, false, false) => Some(DateFields::Y),
        _ => return None,
    };
    let (hour, minute, second) = (
        has_field(tokens, "hHKk"),
        has_field(tokens, "m"),
        has_field(tokens, "s"),
    );
    let fraction = field_width(tokens, "S").map(|(_, width)| width);
    let time = if hour || minute || second || fraction.is_some() {
        Some(match fraction {
            Some(1) => TimePrecision::Subsecond(SubsecondDigits::S1),
            Some(2) => TimePrecision::Subsecond(SubsecondDigits::S2),
            Some(_) => TimePrecision::Subsecond(SubsecondDigits::S3),
            None if second => TimePrecision::Second,
            None if minute => TimePrecision::Minute,
            None => TimePrecision::Hour,
        })
    } else {
        None
    };
    if date.is_none() && time.is_none() {
        return None;
    }
    let length = if let Some((_, width)) = field_width(tokens, "ML") {
        match width {
            1 | 2 => Length::Short,
            3 => Length::Medium,
            _ => Length::Long,
        }
    } else if let Some((_, width)) = field_width(tokens, "Eec") {
        if width >= 4 {
            Length::Long
        } else {
            Length::Short
        }
    } else if time.is_some() {
        Length::Short
    } else {
        Length::Medium
    };
    // A numeric year requested explicitly is shown in full; `Auto` would
    // abbreviate it for the short length. ICU4X keeps the interval patterns
    // for full numeric years only with the `Full` year style.
    let year_style = if has_field(tokens, "G") {
        Some(YearStyle::WithEra)
    } else if year
        && length == Length::Short
        && field_width(tokens, "yUr").is_none_or(|(_, width)| width == 1)
    {
        Some(YearStyle::Full)
    } else {
        None
    };
    Some(RangeSpec {
        date,
        length,
        year_style,
        time,
    })
}

/// The zoned input of `t` under the format's time zone; Temporal plain
/// values are formatted without a time-zone conversion.
fn zoned_input(
    slots: &Slots,
    t: f64,
    plain: bool,
) -> Option<ZonedDateTime<Iso, icu_time::TimeZoneInfo<icu_time::zone::models::AtTime>>> {
    let (zone, offset_seconds) = if plain {
        (TimeZone::UNKNOWN, 0)
    } else {
        zone_at(slot(slots, "timeZone"), t).ok()?
    };
    let local = t as i64 + i64::from(offset_seconds) * 1000;
    let date = Date::from_rata_die(
        RataDie::new(UNIX_EPOCH_RATA_DIE + local.div_euclid(MS_PER_DAY)),
        Iso,
    );
    let of_day = local.rem_euclid(MS_PER_DAY);
    let time = Time::try_new(
        (of_day / 3_600_000) as u8,
        (of_day % 3_600_000 / 60_000) as u8,
        (of_day % 60_000 / 1000) as u8,
        (of_day % 1000) as u32 * 1_000_000,
    )
    .ok()?;
    let offset = UtcOffset::try_from_seconds(offset_seconds).ok()?;
    let zone = zone
        .with_offset(Some(offset))
        .at_date_time(icu_time::DateTime { date, time });
    Some(ZonedDateTime { date, time, zone })
}

/// The locale's CLDR date-range separator (the `shared` literal of a
/// `YMD` interval), used by the specification fallback so every range uses
/// the same separator as the interval-pattern path.
fn range_separator(locale: &Locale) -> Option<String> {
    let formatter = DateRangeFormatter::<YMD>::try_new(locale.into(), YMD::short()).ok()?;
    let start = Date::from_rata_die(RataDie::new(UNIX_EPOCH_RATA_DIE), Iso);
    let end = Date::from_rata_die(RataDie::new(UNIX_EPOCH_RATA_DIE + 1), Iso);
    let time = Time::start_of_day();
    let zone = TimeZone::UNKNOWN
        .with_offset(Some(UtcOffset::zero()))
        .at_date_time(icu_time::DateTime { date: start, time });
    let input = ZonedDateTime {
        date: start,
        time,
        zone,
    };
    let end_input = ZonedDateTime {
        date: end,
        time,
        zone,
    };
    let mut sink = Sink::default();
    formatter
        .format(&input, &end_input)
        .write_to_parts(&mut sink)
        .ok()?;
    let parts = parts_from_spans(&sink);
    let mut shared = String::new();
    let mut seen_start = false;
    for part in parts {
        match part.source {
            Some("startRange") => seen_start = true,
            Some("endRange") => break,
            Some("shared") if seen_start && part.kind == "literal" => shared.push_str(&part.text),
            _ => {}
        }
    }
    (!shared.is_empty()).then_some(shared)
}

/// The parts of a date-and-time pattern that belong to the time of day.
fn is_time_part(kind: &str) -> bool {
    matches!(
        kind,
        "hour" | "minute" | "second" | "fractionalSecond" | "dayPeriod"
    )
}

/// A date-time range on a single day: CLDR shows the shared date once and
/// both times (`{date}, {timeRange}`). ICU4X's date-time and time interval
/// patterns omit seconds, so the time range is composed from the two single
/// formats instead.
fn same_date_time_range(first: &[FPart], second: &[FPart], separator: &str) -> Option<Vec<FPart>> {
    let first_time = first.iter().position(|part| is_time_part(part.kind))?;
    let second_time = second.iter().position(|part| is_time_part(part.kind))?;
    if first_time == 0
        || second_time == 0
        || first[..first_time] != second[..second_time]
        || !first[..first_time]
            .iter()
            .any(|part| matches!(part.kind, "year" | "month" | "day"))
    {
        return None;
    }
    let mut parts: Vec<FPart> = first[..first_time].to_vec();
    for part in &mut parts {
        part.source = Some("shared");
    }
    for part in &first[first_time..] {
        let mut part = part.clone();
        part.source = Some("startRange");
        parts.push(part);
    }
    let mut glue = FPart::new("literal", separator);
    glue.source = Some("shared");
    parts.push(glue);
    for part in &second[second_time..] {
        let mut part = part.clone();
        part.source = Some("endRange");
        parts.push(part);
    }
    Some(parts)
}

/// Formats `start..end` with ICU4X's CLDR interval patterns. `reference` is
/// the formatter's own single-value output; the interval path is used only
/// when ICU4X's field set reproduces it exactly, so a pattern the typed field
/// sets cannot express keeps the specification fallback.
fn interval_range_parts(
    slots: &Slots,
    start: f64,
    end: f64,
    source: Option<(&str, bool)>,
    reference: &[FPart],
) -> Option<Vec<FPart>> {
    let (pattern, plain) = match source {
        Some((pattern, plain)) => (pattern, plain),
        None => (slot(slots, "pattern"), false),
    };
    let tokens = tokenize(pattern);
    // ICU4X has no `k` field: the formatter rewrites `h24` patterns itself.
    if has_field(&tokens, "k") {
        return None;
    }
    let spec = range_spec(&tokens)?;
    if !matches!(slot(slots, "calendar"), "gregory" | "iso8601") {
        return None;
    }
    let hour_cycle = if has_field(&tokens, "h") {
        "h12"
    } else if has_field(&tokens, "K") {
        "h11"
    } else {
        "h23"
    };
    // Request only the keywords the field set needs: a redundant hour-cycle
    // keyword changes the selected interval pattern skeleton.
    let data_locale = slot(slots, "dataLocale");
    let mut locale = data_locale.parse::<Locale>().ok()?;
    let numbering = slot(slots, "numberingSystem");
    if numbering != super::number::default_numbering_system(data_locale) {
        tag::set_keyword(&mut locale, tag::KEY_NU, Some(numbering));
    }
    let calendar = slot(slots, "calendar");
    if calendar != default_calendar(data_locale) {
        let calendar = if calendar == "iso8601" {
            "gregory"
        } else {
            calendar
        };
        tag::set_keyword(&mut locale, tag::KEY_CA, Some(calendar));
    }
    if spec.time.is_some() {
        tag::set_keyword(&mut locale, tag::KEY_HC, Some(hour_cycle));
    }
    let start_input = zoned_input(slots, start, plain)?;
    let end_input = zoned_input(slots, end, plain)?;
    macro_rules! interval_with {
        ($ty:ty, $field_set:expr) => {{
            let formatter =
                DateRangeFormatter::<$ty>::try_new((&locale).into(), $field_set).ok()?;
            let mut check = Sink::default();
            formatter
                .format(&start_input, &start_input)
                .write_to_parts(&mut check)
                .ok()?;
            if check.text != parts_text(reference) {
                return None;
            }
            let mut sink = Sink::default();
            formatter
                .format(&start_input, &end_input)
                .write_to_parts(&mut sink)
                .ok()?;
            let glue = range_separator(&locale);
            let mut parts = parts_from_spans(&sink);
            // ICU4X's date-time range patterns can drop fields the single
            // format shows (seconds); such a range is not the same pattern.
            for part in reference {
                if part.kind != "literal" && !parts.iter().any(|out| out.kind == part.kind) {
                    return None;
                }
            }
            if let Some(glue) = glue {
                // The interval glue can sit inside a side's pattern span; it
                // is always shared between both sides.
                for part in &mut parts {
                    if part.kind == "literal" && part.text == glue {
                        part.source = Some("shared");
                    }
                }
            }
            return Some(parts);
        }};
    }
    macro_rules! year_fields {
        ($ty:ty) => {{
            let mut fields = <$ty>::short().with_length(spec.length);
            if let Some(style) = spec.year_style {
                fields = fields.with_year_style(style);
            }
            fields
        }};
    }
    match (spec.date, spec.time) {
        (Some(DateFields::YMD), None) => interval_with!(YMD, year_fields!(YMD)),
        (Some(DateFields::YMD), Some(time)) => {
            interval_with!(YMDT, year_fields!(YMDT).with_time_precision(time))
        }
        (Some(DateFields::YMDE), None) => interval_with!(YMDE, year_fields!(YMDE)),
        (Some(DateFields::YMDE), Some(time)) => {
            interval_with!(YMDET, year_fields!(YMDET).with_time_precision(time))
        }
        (Some(DateFields::YM), None) => interval_with!(YM, year_fields!(YM)),
        (Some(DateFields::Y), None) => interval_with!(Y, year_fields!(Y)),
        (Some(DateFields::MD), None) => {
            interval_with!(MD, MD::short().with_length(spec.length))
        }
        (Some(DateFields::MD), Some(time)) => interval_with!(
            MDT,
            MDT::short()
                .with_length(spec.length)
                .with_time_precision(time)
        ),
        (Some(DateFields::MDE), None) => {
            interval_with!(MDE, MDE::short().with_length(spec.length))
        }
        (Some(DateFields::MDE), Some(time)) => interval_with!(
            MDET,
            MDET::short()
                .with_length(spec.length)
                .with_time_precision(time)
        ),
        (Some(DateFields::DE), None) => {
            interval_with!(DE, DE::short().with_length(spec.length))
        }
        (Some(DateFields::DE), Some(time)) => interval_with!(
            DET,
            DET::short()
                .with_length(spec.length)
                .with_time_precision(time)
        ),
        (Some(DateFields::D), None) => interval_with!(D, D::short().with_length(spec.length)),
        (Some(DateFields::D), Some(time)) => interval_with!(
            DT,
            DT::short()
                .with_length(spec.length)
                .with_time_precision(time)
        ),
        (Some(DateFields::E), None) => interval_with!(E, E::short().with_length(spec.length)),
        (Some(DateFields::E), Some(time)) => interval_with!(
            ET,
            ET::short()
                .with_length(spec.length)
                .with_time_precision(time)
        ),
        (Some(DateFields::M), None) => {
            interval_with!(M, M::short().with_length(spec.length))
        }
        (None, Some(time)) => interval_with!(T, T::hm().with_time_precision(time)),
        _ => None,
    }
}

/// Spec: ECMA-402 §11.5.9 PartitionDateTimeRangePattern. Ranges the ICU4X
/// field sets can express use the locale's CLDR interval patterns; a range
/// whose two ends format identically collapses to the single shared value,
/// and any other range keeps the specification's fallback `{0} – {1}`.
pub(crate) fn format_range_parts(
    slots: &Slots,
    start: f64,
    start_source: Option<(&str, bool)>,
    end: f64,
    end_source: Option<(&str, bool)>,
) -> Result<Vec<FPart>, String> {
    let mut first = format_parts(slots, start, start_source)?;
    let mut second = format_parts(slots, end, end_source)?;
    if first == second {
        for part in &mut first {
            part.source = Some("shared");
        }
        return Ok(first);
    }
    let separator_text = slot(slots, "dataLocale")
        .parse::<Locale>()
        .ok()
        .and_then(|locale| range_separator(&locale))
        .unwrap_or_else(|| " \u{2013} ".to_owned());
    if let Some(parts) = same_date_time_range(&first, &second, &separator_text) {
        return Ok(parts);
    }
    if let Some(parts) = interval_range_parts(slots, start, end, start_source, &first) {
        return Ok(parts);
    }
    for part in &mut first {
        part.source = Some("startRange");
    }
    for part in &mut second {
        part.source = Some("endRange");
    }
    let mut separator = FPart::new("literal", separator_text);
    separator.source = Some("shared");
    first.push(separator);
    first.append(&mut second);
    Ok(first)
}

/// Spec: ECMA-402 §11.5.7 FormatDateTime step 1–2 / §11.5.4
/// HandleDateTimeValue for Number time values: TimeClip, RangeError on NaN.
fn clip<'gc>(vm: &mut Interp<'gc>, time: f64) -> Result<f64, Fail<'gc>> {
    let clipped = time_clip(time);
    if clipped.is_nan() {
        return Err(vm.range_error("Invalid time value"));
    }
    Ok(clipped)
}

fn now_ms() -> f64 {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    now.as_secs() as f64 * 1000.0 + f64::from(now.subsec_millis())
}

/// A format argument after ToDateTimeFormattable (ECMA-402 §11.5.3): Temporal
/// objects are passed through, every other value is converted to a Number.
enum FormattableArg {
    Number(f64),
    Temporal(DateTimeFormatValue),
}

fn formattable_argument<'gc>(
    vm: &mut Interp<'gc>,
    value: Val<'gc>,
) -> Result<FormattableArg, Fail<'gc>> {
    if let Some(slot) = temporal::slot_of(vm, value)? {
        return match slot.date_time_format_value() {
            Some(view) => Ok(FormattableArg::Temporal(view)),
            None => Err(vm.type_error("a Temporal.Duration value cannot be formatted")),
        };
    }
    let time = if vm.is_undefined(value) {
        now_ms()
    } else {
        vm.to_number(value)?
    };
    Ok(FormattableArg::Number(time))
}

/// Applies the specification's value checks and reduction to a format
/// argument: TimeClip for Numbers, and the Temporal bridge's calendar check
/// for Temporal values. The result carries the amended pattern of a Temporal
/// value and whether it is a plain value (no time-zone conversion).
fn prepare_argument<'gc>(
    vm: &mut Interp<'gc>,
    slots: &Slots,
    argument: FormattableArg,
) -> Result<(f64, Option<(String, bool)>), Fail<'gc>> {
    match argument {
        FormattableArg::Number(time) => Ok((clip(vm, time)?, None)),
        FormattableArg::Temporal(view) => {
            if view.kind == Class::ZonedDateTime {
                return Err(vm.type_error(
                    "Temporal.ZonedDateTime is not supported by Intl.DateTimeFormat methods",
                ));
            }
            let pattern = temporal_pattern(vm, slots, view)?;
            Ok((view.epoch_ms, Some((pattern, view.is_plain()))))
        }
    }
}

/// The specification's value checks for a Temporal format argument, returning
/// the amended pattern the value formats with: the type's amended format must
/// exist, and the value's calendar must be the format's calendar (ISO is an
/// alias wherever the ISO fields are unambiguous).
fn temporal_pattern<'gc>(
    vm: &mut Interp<'gc>,
    slots: &Slots,
    view: DateTimeFormatValue,
) -> Result<String, Fail<'gc>> {
    let kind = view.kind.name();
    if slots.contains_key(&format!("temporal.{kind}.error")) {
        return Err(vm.type_error(&format!(
            "cannot format a Temporal.{kind} value with this format"
        )));
    }
    if let Some(calendar) = view.calendar
        && calendar != slot(slots, "calendar")
        && !(calendar == "iso8601" && view.kind.has_iso_alias())
    {
        return Err(vm.range_error(&format!(
            "cannot format a Temporal value with calendar {calendar} in locale with calendar {}",
            slot(slots, "calendar")
        )));
    }
    match slots.get(&format!("temporal.{kind}.pattern")) {
        Some(pattern) => Ok(pattern.clone()),
        None => Err(crate::exec::host("missing Temporal format pattern")),
    }
}

/// Spec: the `toLocaleString` methods of the Temporal value types (ECMA-402
/// Temporal integration): `CreateDateTimeFormat` with the type's `required`
/// and `defaults`, then `FormatDateTime`. A `Temporal.Duration` formats
/// through `Intl.DurationFormat` instead.
pub(crate) fn temporal_to_locale_string<'gc>(
    vm: &mut Interp<'gc>,
    slot: &temporal::TemporalSlot,
    locales: Val<'gc>,
    options: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    if let temporal::TemporalSlot::Duration(duration) = slot {
        return super::duration::duration_to_locale_string(vm, duration, locales, options);
    }
    let Some(view) = slot.date_time_format_value() else {
        return Err(vm.type_error("a Temporal.Duration value cannot be formatted"));
    };
    let (required, defaults) = match view.kind {
        Class::PlainDate | Class::PlainYearMonth | Class::PlainMonthDay => {
            (Required::Date, Defaults::Date)
        }
        Class::PlainTime => (Required::Time, Defaults::Time),
        _ => (Required::Any, Defaults::All),
    };
    let identifier = slot.time_zone_identifier();
    let zone = match &identifier {
        Some(identifier) => ZoneRequest::Instance(identifier),
        None if view.kind == Class::ZonedDateTime => {
            return Err(crate::exec::host(
                "a ZonedDateTime value lost its time zone",
            ));
        }
        None => ZoneRequest::Option,
    };
    let slots = initialize(vm, locales, options, required, defaults, zone)?;
    let pattern = temporal_pattern(vm, &slots, view)?;
    let parts = format_parts(&slots, view.epoch_ms, Some((&pattern, view.is_plain())))
        .map_err(crate::exec::host)?;
    vm.new_string(&parts_text(&parts))
}

/// Spec: ECMA-262 §21.4.4.38–40 as redefined by ECMA-402 §20.4.1–3
/// (`Date.prototype.toLocaleString` / `toLocaleDateString` /
/// `toLocaleTimeString`).
pub(crate) fn date_to_locale_string<'gc>(
    vm: &mut Interp<'gc>,
    time: f64,
    locales: Val<'gc>,
    options: Val<'gc>,
    required: Required,
    defaults: Defaults,
) -> Result<Val<'gc>, Fail<'gc>> {
    if time.is_nan() {
        return vm.new_string("Invalid Date");
    }
    let slots = initialize(
        vm,
        locales,
        options,
        required,
        defaults,
        ZoneRequest::Option,
    )?;
    let parts = format_parts(&slots, time, None).map_err(crate::exec::host)?;
    vm.new_string(&parts_text(&parts))
}

/// Spec: ECMA-402 §11.3.7 Intl.DateTimeFormat.prototype.resolvedOptions.
fn resolved_options<'gc>(vm: &mut Interp<'gc>, slots: &Slots) -> Result<Val<'gc>, Fail<'gc>> {
    let object = vm.new_object()?;
    for name in ["locale", "calendar", "numberingSystem", "timeZone"] {
        set_string(vm, object, name, slot(slots, name))?;
    }
    if let Some(cycle) = slots.get("hourCycle") {
        set_string(vm, object, "hourCycle", cycle)?;
        vm.create_data_str(
            object,
            "hour12",
            Val::bool(matches!(cycle.as_str(), "h11" | "h12")),
        )?;
    }
    if !slots.contains_key("dateStyle") && !slots.contains_key("timeStyle") {
        for (name, value) in pattern_components(&tokenize(slot(slots, "pattern"))) {
            if name == "fractionalSecondDigits" {
                let digits = value.parse::<f64>().unwrap_or(0.0);
                vm.create_data_str(object, name, Val::number(digits))?;
            } else {
                set_string(vm, object, name, &value)?;
            }
        }
    }
    for name in ["dateStyle", "timeStyle"] {
        if let Some(style) = slots.get(name) {
            set_string(vm, object, name, style)?;
        }
    }
    Ok(object)
}

pub(super) fn call<'gc>(
    vm: &mut Interp<'gc>,
    id: u32,
    c: &Call<'_, 'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    match id {
        // Spec: §11.1.1 Intl.DateTimeFormat ( [ locales [ , options ] ] ).
        N_CTOR => {
            let object = create_instance(vm, c, SVC_DATE_TIME_FORMAT, "DateTimeFormat")?;
            let slots = initialize(
                vm,
                c.arg(0),
                c.arg(1),
                Required::Any,
                Defaults::Date,
                ZoneRequest::Option,
            )?;
            set_slots(vm, object, &slots)?;
            chain_legacy(vm, c, "DateTimeFormat", object)
        }
        N_SUPPORTED_LOCALES_OF => supported_locales_of(vm, c.arg(0), c.arg(1)),
        // Spec: §11.3.3 get Intl.DateTimeFormat.prototype.format.
        N_GET_FORMAT => {
            let (object, _) = unwrap_legacy(
                vm,
                c,
                SVC_DATE_TIME_FORMAT,
                "DateTimeFormat",
                "Intl.DateTimeFormat.prototype.format",
            )?;
            if let Some(bound) = home_of(vm, object)? {
                return Ok(bound);
            }
            let bound = bound_function(vm, c.callee, N_BOUND_FORMAT, 1, object)?;
            set_home(vm, object, bound)?;
            Ok(bound)
        }
        // Spec: §11.5.2 DateTime Format Functions.
        N_BOUND_FORMAT => {
            let Some(object) = home_of(vm, c.callee)? else {
                return Err(crate::exec::host(
                    "bound DateTimeFormat function lost its target",
                ));
            };
            let slots = require_slots(
                vm,
                object,
                SVC_DATE_TIME_FORMAT,
                "Intl.DateTimeFormat format function",
            )?;
            let argument = formattable_argument(vm, c.arg(0))?;
            let (time, view) = prepare_argument(vm, &slots, argument)?;
            let parts = format_parts(&slots, time, temporal_source(view.as_ref()))
                .map_err(crate::exec::host)?;
            vm.new_string(&parts_text(&parts))
        }
        // Spec: §11.3.4 Intl.DateTimeFormat.prototype.formatToParts.
        N_FORMAT_TO_PARTS => {
            let slots = require_slots(
                vm,
                c.this,
                SVC_DATE_TIME_FORMAT,
                "Intl.DateTimeFormat.prototype.formatToParts",
            )?;
            let argument = formattable_argument(vm, c.arg(0))?;
            let (time, view) = prepare_argument(vm, &slots, argument)?;
            let parts = format_parts(&slots, time, temporal_source(view.as_ref()))
                .map_err(crate::exec::host)?;
            parts_array(vm, &parts, None)
        }
        // Spec: §11.3.5 formatRange / §11.3.6 formatRangeToParts.
        N_FORMAT_RANGE | N_FORMAT_RANGE_TO_PARTS => {
            let slots = require_slots(
                vm,
                c.this,
                SVC_DATE_TIME_FORMAT,
                "Intl.DateTimeFormat.prototype.formatRange",
            )?;
            if vm.is_undefined(c.arg(0)) || vm.is_undefined(c.arg(1)) {
                return Err(vm.type_error("formatRange requires a start and an end date"));
            }
            let start_argument = formattable_argument(vm, c.arg(0))?;
            let end_argument = formattable_argument(vm, c.arg(1))?;
            // Spec: §11.5.9 PartitionDateTimeRangePattern step 5 — both ends
            // must be the same Temporal class, or both plain Numbers.
            match (&start_argument, &end_argument) {
                (FormattableArg::Temporal(start), FormattableArg::Temporal(end))
                    if start.kind != end.kind =>
                {
                    return Err(
                        vm.type_error("formatRange requires two Temporal values of the same type")
                    );
                }
                (FormattableArg::Temporal(_), FormattableArg::Number(_))
                | (FormattableArg::Number(_), FormattableArg::Temporal(_)) => {
                    return Err(
                        vm.type_error("formatRange requires two Temporal values or two Numbers")
                    );
                }
                _ => {}
            }
            let (start, start_view) = prepare_argument(vm, &slots, start_argument)?;
            let (end, end_view) = prepare_argument(vm, &slots, end_argument)?;
            let parts = format_range_parts(
                &slots,
                start,
                temporal_source(start_view.as_ref()),
                end,
                temporal_source(end_view.as_ref()),
            )
            .map_err(crate::exec::host)?;
            if id == N_FORMAT_RANGE {
                vm.new_string(&parts_text(&parts))
            } else {
                parts_array(vm, &parts, None)
            }
        }
        N_RESOLVED_OPTIONS => {
            let (_, slots) = unwrap_legacy(
                vm,
                c,
                SVC_DATE_TIME_FORMAT,
                "DateTimeFormat",
                "Intl.DateTimeFormat.prototype.resolvedOptions",
            )?;
            resolved_options(vm, &slots)
        }
        _ => Err(crate::exec::host(format!(
            "unknown Intl.DateTimeFormat native {id}"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn amended(
        explicit: &HashMap<&'static str, String>,
        date_style: Option<&str>,
        time_style: Option<&str>,
        kind: Class,
    ) -> Amended {
        amended_format(explicit, date_style, time_style, kind).unwrap_or_else(|| Amended {
            fields: HashMap::new(),
            date_style: None,
            time_style: None,
        })
    }

    fn explicit(pairs: &[(&'static str, &str)]) -> HashMap<&'static str, String> {
        pairs
            .iter()
            .map(|(name, value)| (*name, (*value).to_owned()))
            .collect()
    }

    #[test]
    fn temporal_amendment_removes_and_defaults_components() {
        // `era` alone leaves the default date components, but a plain time
        // request drops it and takes the time defaults.
        let era = explicit(&[("era", "narrow")]);
        let time = amended(&era, None, None, Class::PlainTime);
        assert!(!time.fields.contains_key("era"));
        for name in ["hour", "minute", "second"] {
            assert_eq!(time.fields.get(name).map(String::as_str), Some("numeric"));
        }
        let date = amended(&era, None, None, Class::PlainDate);
        assert_eq!(date.fields.get("era").map(String::as_str), Some("narrow"));
        for name in ["year", "month", "day"] {
            assert_eq!(date.fields.get(name).map(String::as_str), Some("numeric"));
        }
        // Month-day keeps the era only when it still has a component.
        let month_day = amended(&era, None, None, Class::PlainMonthDay);
        assert!(!month_day.fields.contains_key("era"));
        assert!(month_day.fields.contains_key("month"));

        // A request naming only a component the value cannot supply is an
        // error, not a default.
        assert!(
            amended_format(
                &explicit(&[("hour", "2-digit")]),
                None,
                None,
                Class::PlainDate
            )
            .is_none()
        );
        assert!(
            amended_format(
                &explicit(&[("day", "2-digit")]),
                None,
                None,
                Class::PlainYearMonth
            )
            .is_none()
        );
        assert!(
            amended_format(
                &explicit(&[("year", "numeric")]),
                None,
                None,
                Class::PlainMonthDay
            )
            .is_none()
        );
        assert!(amended_format(&era, None, None, Class::PlainTime).is_some());

        // Styles are narrowed to the components a partial date can show.
        let year_month = amended(&HashMap::new(), Some("short"), None, Class::PlainYearMonth);
        assert_eq!(
            year_month.fields.get("year").map(String::as_str),
            Some("2-digit")
        );
        assert_eq!(
            year_month.fields.get("month").map(String::as_str),
            Some("numeric")
        );
        assert!(year_month.date_style.is_none());

        // A long time style loses its time-zone name but keeps the time.
        let date_time = amended(&HashMap::new(), None, Some("long"), Class::PlainDateTime);
        assert!(!date_time.fields.contains_key("timeZoneName"));
        assert!(date_time.fields.contains_key("hour"));
    }

    #[test]
    fn zoned_date_time_amendment_names_the_zone() {
        // No explicit components: the value's own zone is part of the format.
        let empty = HashMap::new();
        let zoned = amended(&empty, None, None, Class::ZonedDateTime);
        for name in ["year", "month", "day", "hour", "minute", "second"] {
            assert_eq!(zoned.fields.get(name).map(String::as_str), Some("numeric"));
        }
        assert_eq!(
            zoned.fields.get("timeZoneName").map(String::as_str),
            Some("short")
        );

        // An explicit component is the whole request: no defaults, no zone.
        let hour = amended(
            &explicit(&[("hour", "numeric")]),
            None,
            None,
            Class::ZonedDateTime,
        );
        assert_eq!(hour.fields.len(), 1);
        assert!(hour.fields.contains_key("hour"));

        // An explicit zone name keeps its requested width.
        let named = amended(
            &explicit(&[("timeZoneName", "long")]),
            None,
            None,
            Class::ZonedDateTime,
        );
        assert_eq!(
            named.fields.get("timeZoneName").map(String::as_str),
            Some("long")
        );
    }

    /// The hour field width of the `hour` + `minute` pattern in `hour_cycle`.
    fn hour_width(hour_cycle: &str) -> Option<usize> {
        let fields = explicit(&[("hour", "numeric"), ("minute", "numeric")]);
        let tokens =
            resolve_pattern("en", "gregory", "latn", hour_cycle, &fields, None, None).ok()?;
        tokens.iter().find_map(|token| match token {
            Token::Field('h' | 'H' | 'K' | 'k', count) => Some(*count),
            _ => None,
        })
    }

    #[test]
    fn twenty_four_hour_cycles_use_two_hour_digits() {
        // UTS #35 writes the 24-hour cycles with a two-digit hour, and the
        // h11/h12 cycles keep the requested width.
        assert_eq!(hour_width("h23"), Some(2));
        assert_eq!(hour_width("h24"), Some(2));
        assert_eq!(hour_width("h11"), Some(1));
        assert_eq!(hour_width("h12"), Some(1));
    }

    #[test]
    fn a_zero_offset_formats_as_gmt() {
        // The zero offset has no zone identifier: it formats through the GMT
        // zone, whose name is CLDR's zero-offset text. Other offsets keep the
        // fixed-offset fallback.
        // (has a zone identifier, offset in seconds).
        let resolved = |text: &str| {
            zone_at(text, 0.0)
                .ok()
                .map(|(zone, offset)| (zone != TimeZone::UNKNOWN, offset))
        };
        assert_eq!(resolved("+00:00"), Some((true, 0)));
        assert_eq!(resolved("+05:30"), Some((false, 19_800)));
    }

    #[test]
    fn day_period_patterns_use_the_ordinary_space() {
        // CLDR writes a narrow no-break space before the day period; ICU's
        // pattern writer emits an ordinary space, and ECMA-402 tests compare
        // against that output.
        let tokens = tokenize("h:mm:ss\u{202f}a");
        assert_eq!(serialize(&tokens), "h:mm:ss a");
        let tokens = tokenize("h\u{202f}a");
        assert_eq!(serialize(&tokens), "h a");
    }

    #[test]
    fn supported_time_zones_are_primary_and_sorted() {
        let zones = supported_time_zones();
        assert!(zones.iter().any(|zone| zone == "UTC"));
        assert!(zones.iter().any(|zone| zone == "Etc/GMT+1"));
        assert!(!zones.iter().any(|zone| zone == "Etc/UTC"));
        assert!(zones.windows(2).all(|pair| pair[0] <= pair[1]));
    }
}
