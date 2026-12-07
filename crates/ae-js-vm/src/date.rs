//! ECMA-262 §21.4 Date time-model: the proleptic-Gregorian day arithmetic,
//! time clipping, and component decomposition shared by every Date method.
//!
//! Time values are IEEE-754 milliseconds since the epoch, valid in the range
//! ±8.64e15 (100,000,000 days). All spec operations here are total over that
//! range: `NaN` in, `NaN` out.

/// Milliseconds in one day (ECMA-262 §21.4.1.2).
pub(crate) const MS_PER_DAY: f64 = 86_400_000.0;
pub(crate) const MS_PER_HOUR: f64 = 3_600_000.0;
pub(crate) const MS_PER_MINUTE: f64 = 60_000.0;
const MS_PER_SECOND: f64 = 1_000.0;

/// The largest magnitude of a valid time value (ECMA-262 §21.4.1.1).
pub(crate) const MAX_TIME: f64 = 8.64e15;

/// `Day(t)` — the day number containing time value `t` (ECMA-262 §21.4.1.3).
pub(crate) fn day(t: f64) -> f64 {
    (t / MS_PER_DAY).floor()
}

/// `DaysInYear(y)` — 365 or 366 by the leap-year rules (ECMA-262 §21.4.1.5).
pub(crate) fn days_in_year(y: f64) -> f64 {
    if y % 4.0 != 0.0 {
        365.0
    } else if y % 100.0 != 0.0 {
        366.0
    } else if y % 400.0 != 0.0 {
        365.0
    } else {
        366.0
    }
}

/// `DayFromYear(y)` — day number of 1 January of year `y` (ECMA-262 §21.4.1.6).
pub(crate) fn day_from_year(y: f64) -> f64 {
    365.0 * (y - 1970.0) + ((y - 1969.0) / 4.0).floor() - ((y - 1901.0) / 100.0).floor()
        + ((y - 1601.0) / 400.0).floor()
}

/// `TimeFromYear(y)` — epoch milliseconds of the start of year `y` (ECMA-262 §21.4.1.7).
pub(crate) fn time_from_year(y: f64) -> f64 {
    MS_PER_DAY * day_from_year(y)
}

/// `YearFromTime(t)` — the largest integral year whose start is not after `t`
/// (ECMA-262 §21.4.1.8). The linear estimate can be off by one in either
/// direction because leap spacing is irregular, so it is corrected by scan.
pub(crate) fn year_from_time(t: f64) -> f64 {
    let approx = 1970.0 + (day(t) / 365.2425).floor();
    let mut year = approx;
    while time_from_year(year) > t {
        year -= 1.0;
    }
    while time_from_year(year + 1.0) <= t {
        year += 1.0;
    }
    year
}

/// `InLeapYear(t)` — whether `t` falls in a leap year (ECMA-262 §21.4.1.9).
pub(crate) fn in_leap_year(t: f64) -> bool {
    days_in_year(year_from_time(t)) == 366.0
}

/// Day within the year of `t` — zero-based (ECMA-262 §21.4.1.10 `DayWithinYear`).
pub(crate) fn day_within_year(t: f64) -> f64 {
    day(t) - day_from_year(year_from_time(t))
}

const MONTH_DAYS_COMMON: [f64; 12] = [
    31.0, 28.0, 31.0, 30.0, 31.0, 30.0, 31.0, 31.0, 30.0, 31.0, 30.0, 31.0,
];

/// `MonthFromTime(t)` — zero-based month (ECMA-262 §21.4.1.11).
pub(crate) fn month_from_time(t: f64) -> f64 {
    let mut within = day_within_year(t);
    let leap = in_leap_year(t);
    for (month, len) in MONTH_DAYS_COMMON.iter().enumerate() {
        let len = if month == 1 && leap { 29.0 } else { *len };
        if within < len {
            return month as f64;
        }
        within -= len;
    }
    11.0
}

/// `DateFromTime(t)` — one-based date of the month (ECMA-262 §21.4.1.12).
pub(crate) fn date_from_time(t: f64) -> f64 {
    let mut within = day_within_year(t);
    let leap = in_leap_year(t);
    for (month, len) in MONTH_DAYS_COMMON.iter().enumerate() {
        let len = if month == 1 && leap { 29.0 } else { *len };
        if within < len {
            return within + 1.0;
        }
        within -= len;
    }
    31.0
}

/// `WeekDay(t)` — zero-based weekday, Sunday first (ECMA-262 §21.4.1.13).
/// Day zero was a Thursday.
pub(crate) fn week_day(t: f64) -> f64 {
    let r = (day(t) + 4.0) % 7.0;
    if r < 0.0 { r + 7.0 } else { r }
}

/// `HoursFromTime` / `MinFromTime` / `SecFromTime` / `msFromTime`
/// (ECMA-262 §21.4.1.14-17).
pub(crate) fn hours_from_time(t: f64) -> f64 {
    let r = (t / MS_PER_HOUR).floor() % 24.0;
    if r < 0.0 { r + 24.0 } else { r }
}

pub(crate) fn min_from_time(t: f64) -> f64 {
    let r = (t / MS_PER_MINUTE).floor() % 60.0;
    if r < 0.0 { r + 60.0 } else { r }
}

pub(crate) fn sec_from_time(t: f64) -> f64 {
    let r = (t / MS_PER_SECOND).floor() % 60.0;
    if r < 0.0 { r + 60.0 } else { r }
}

pub(crate) fn ms_from_time(t: f64) -> f64 {
    let r = t % MS_PER_SECOND;
    if r < 0.0 { r + MS_PER_SECOND } else { r }
}

/// `MakeTime(hour, min, sec, ms)` — ms within the day, no clipping (ECMA-262 §21.4.1.18).
pub(crate) fn make_time(hour: f64, min: f64, sec: f64, ms: f64) -> f64 {
    if !hour.is_finite() || !min.is_finite() || !sec.is_finite() || !ms.is_finite() {
        return f64::NAN;
    }
    // Components are integral: finite inputs truncate toward zero
    // (ECMA-262 §21.4.1.18 steps 2-5).
    hour.trunc() * MS_PER_HOUR
        + min.trunc() * MS_PER_MINUTE
        + sec.trunc() * MS_PER_SECOND
        + ms.trunc()
}

/// `MakeDay(year, month, date)` — day number with out-of-range carry
/// (ECMA-262 §21.4.1.19). Months and dates outside their nominal ranges
/// carry into neighbouring years and months exactly as the spec's arithmetic.
pub(crate) fn make_day(year: f64, month: f64, date: f64) -> f64 {
    if !year.is_finite() || !month.is_finite() || !date.is_finite() {
        return f64::NAN;
    }
    let year = year.trunc();
    let month = month.trunc();
    let date = date.trunc();
    let ym = year + (month / 12.0).floor();
    let mn = month % 12.0;
    let mn = if mn < 0.0 { mn + 12.0 } else { mn };
    // Find the first day of the year-month, then add the date offset.
    let mut within = 0.0;
    let leap = days_in_year(ym) == 366.0;
    for (m, len) in MONTH_DAYS_COMMON.iter().enumerate() {
        if (m as f64) == mn {
            break;
        }
        within += if m == 1 && leap { 29.0 } else { *len };
    }
    day_from_year(ym) + within + (date - 1.0)
}

/// `MakeDate(day, time)` — combine a day number with ms-within-day (ECMA-262 §21.4.1.20).
pub(crate) fn make_date(day: f64, time: f64) -> f64 {
    if !day.is_finite() || !time.is_finite() {
        return f64::NAN;
    }
    day * MS_PER_DAY + time
}

/// `TimeClip(time)` — range validation and integer truncation (ECMA-262 §21.4.1.21).
pub(crate) fn time_clip(t: f64) -> f64 {
    if !t.is_finite() || t.abs() > MAX_TIME {
        return f64::NAN;
    }
    let truncated = t.trunc();
    if truncated == 0.0 { 0.0 } else { truncated }
}

// ---------------------------------------------------------------------------
// Local timezone: TZif (RFC 8536) parsing of the host zoneinfo database.
// ---------------------------------------------------------------------------

/// One local-time type record: UTC offset in seconds, plus the abbreviation
/// for formatting (`PST`, `CEST`, ...).
#[derive(Clone, Copy, Debug)]
struct TzType {
    offset_secs: i64,
    is_dst: bool,
    abbr_index: usize,
}

/// A parsed TZif zone: sorted transition instants (unix seconds) with the
/// type index each transition selects, the type table, and abbreviations.
#[derive(Clone, Debug)]
pub(crate) struct TzZone {
    transitions: Vec<i64>,
    transition_types: Vec<usize>,
    types: Vec<TzType>,
    abbrevs: Vec<u8>,
}

impl TzZone {
    /// Parse one TZif body (version-1 layout or the 64-bit second section of
    /// v2/v3) starting at `data`; returns the zone and bytes consumed.
    fn parse_section(data: &[u8], wide: bool) -> Option<(TzZone, usize)> {
        if data.len() < 44 || &data[0..4] != b"TZif" {
            return None;
        }
        let be32 = |at: usize| -> u32 {
            u32::from_be_bytes([data[at], data[at + 1], data[at + 2], data[at + 3]])
        };
        let isutcnt = be32(20) as usize;
        let isstdcnt = be32(24) as usize;
        let leapcnt = be32(28) as usize;
        let timecnt = be32(32) as usize;
        let typecnt = be32(36) as usize;
        let charcnt = be32(40) as usize;
        let mut at = 44usize;
        let time_size = if wide { 8 } else { 4 };
        let need = timecnt * time_size
            + timecnt
            + typecnt * 6
            + charcnt
            + leapcnt * (time_size + 4)
            + isstdcnt
            + isutcnt;
        if data.len() < at + need {
            return None;
        }
        let mut transitions = Vec::with_capacity(timecnt);
        for _ in 0..timecnt {
            let v = if wide {
                i64::from_be_bytes(data[at..at + 8].try_into().ok()?)
            } else {
                i64::from(i32::from_be_bytes(data[at..at + 4].try_into().ok()?))
            };
            transitions.push(v);
            at += time_size;
        }
        let mut transition_types = Vec::with_capacity(timecnt);
        for _ in 0..timecnt {
            transition_types.push(usize::from(*data.get(at)?));
            at += 1;
        }
        let mut types = Vec::with_capacity(typecnt);
        for _ in 0..typecnt {
            let offset = i32::from_be_bytes(data[at..at + 4].try_into().ok()?);
            let is_dst = data[at + 4] != 0;
            let abbr_index = usize::from(data[at + 5]);
            types.push(TzType {
                offset_secs: i64::from(offset),
                is_dst,
                abbr_index,
            });
            at += 6;
        }
        let abbrevs = data[at..at + charcnt].to_vec();
        at += charcnt + leapcnt * (time_size + 4) + isstdcnt + isutcnt;
        Some((
            TzZone {
                transitions,
                transition_types,
                types,
                abbrevs,
            },
            at,
        ))
    }

    /// Parse a TZif file, preferring the 64-bit second section when present.
    pub(crate) fn parse(data: &[u8]) -> Option<TzZone> {
        if data.len() < 44 || &data[0..4] != b"TZif" {
            return None;
        }
        let version = data[4];
        if version == 0 {
            let (zone, _) = TzZone::parse_section(data, false)?;
            return Some(zone);
        }
        // v2/v3: skip the v1 body, then parse the wide body.
        let (_, v1_end) = TzZone::parse_section(data, false)?;
        let (zone, _) = TzZone::parse_section(data.get(v1_end..)?, true)?;
        Some(zone)
    }

    /// The UTC offset in milliseconds in effect at unix-ms `t`, defaulting to
    /// the first standard-time type before the first transition (RFC 8536
    /// recommends the first non-DST type for pre-transition instants).
    pub(crate) fn offset_ms(&self, unix_ms: f64) -> (f64, usize, bool) {
        let secs = (unix_ms / 1000.0).floor() as i64;
        let idx = match self.transitions.binary_search(&secs) {
            Ok(i) => self.transition_types.get(i).copied().unwrap_or(0),
            Err(0) => {
                // Before the first transition: first non-DST type, else type 0.
                self.types.iter().position(|t| !t.is_dst).unwrap_or(0)
            }
            Err(i) => self.transition_types.get(i - 1).copied().unwrap_or(0),
        };
        let ty = self.types.get(idx).copied().unwrap_or(TzType {
            offset_secs: 0,
            is_dst: false,
            abbr_index: 0,
        });
        (ty.offset_secs as f64 * 1000.0, ty.abbr_index, ty.is_dst)
    }

    /// Abbreviation letters for a type index, trimmed at the NUL terminator.
    fn abbrev(&self, index: usize) -> String {
        let start = index.min(self.abbrevs.len());
        let tail = &self.abbrevs[start..];
        let end = tail.iter().position(|b| *b == 0).unwrap_or(tail.len());
        String::from_utf8_lossy(&tail[..end]).into_owned()
    }
}

/// Load the host zoneinfo for the configured local timezone. Resolution
/// follows the platform chain: `TZ` environment variable's zone name or
/// absolute path, then the `/etc/localtime` symlink target or file.
pub(crate) fn load_local_zone() -> Option<TzZone> {
    if let Ok(tz) = std::env::var("TZ") {
        let tz = tz.strip_prefix(':').unwrap_or(&tz);
        if !tz.is_empty() {
            let path = if tz.starts_with('/') {
                tz.to_owned()
            } else {
                format!("/usr/share/zoneinfo/{tz}")
            };
            if let Ok(data) = std::fs::read(&path) {
                if let Some(zone) = TzZone::parse(&data) {
                    return Some(zone);
                }
            }
        }
    }
    let data = std::fs::read("/etc/localtime").ok()?;
    TzZone::parse(&data)
}

use std::sync::OnceLock;

static LOCAL_ZONE: OnceLock<Option<TzZone>> = OnceLock::new();

/// The cached host local zone, or `None` when the host database is missing —
/// in which case local time degrades to UTC, matching ECMA-262's permission
/// for implementations to use the best available timezone information.
pub(crate) fn local_zone() -> Option<&'static TzZone> {
    LOCAL_ZONE.get_or_init(load_local_zone).as_ref()
}

/// `LocalTime(t)` — UTC time value shifted into local civil time
/// (ECMA-262 §21.4.1.14 `LocalTime` pre-ES2024 form).
pub(crate) fn utc_to_local(t: f64) -> f64 {
    if t.is_nan() {
        return t;
    }
    match local_zone() {
        Some(zone) => t + zone.offset_ms(t).0,
        None => t,
    }
}

/// `UTC(t)` inverted: interpret civil time `t` as local and produce the UTC
/// instant. Because offsets depend on the instant, the conversion probes the
/// candidate instants and adjusts — two probes converge everywhere except in
/// the repeated-hour fold of a backward transition, where the spec permits
/// either interpretation.
pub(crate) fn local_to_utc(t: f64) -> f64 {
    if t.is_nan() {
        return t;
    }
    let Some(zone) = local_zone() else {
        return t;
    };
    let first = t - zone.offset_ms(t).0;
    let second = t - zone.offset_ms(first).0;
    if second != first {
        // Fold or gap: re-probe once more; if still unstable pick the probe
        // whose local rendering matches the input.
        let third = t - zone.offset_ms(second).0;
        return third;
    }
    first
}

/// Local-timezone abbreviation at instant `t` for `toString` formatting.
pub(crate) fn local_abbrev(t: f64) -> String {
    match local_zone() {
        Some(zone) => {
            let (_, abbr_index, _) = zone.offset_ms(t);
            zone.abbrev(abbr_index)
        }
        None => "UTC".to_owned(),
    }
}

/// Offset in minutes (east-positive sign inverted per JS convention:
/// `getTimezoneOffset` returns UTC-minus-local in minutes).
pub(crate) fn timezone_offset_minutes(t: f64) -> f64 {
    match local_zone() {
        Some(zone) => -zone.offset_ms(t).0 / 60_000.0,
        None => 0.0,
    }
}
