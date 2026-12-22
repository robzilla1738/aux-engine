//! The ECMAScript `Temporal` object graph (TC39 Temporal proposal, Stage 3).
//!
//! `temporal_rs` carries every calendar, time-zone, parsing, arithmetic and
//! rounding algorithm (SPEC §14 / §25). This module owns only the ECMAScript
//! side of the contract: internal slots, brand checks, argument and option
//! coercion in the observable order the specification mandates, and the
//! conversion of results back into engine values.

mod convert;
/// `ToTemporalDuration` (§7.5.12), shared with `Intl.DurationFormat`'s
/// `ToDurationRecord` (ECMA-402 §13.5.3).
pub(crate) use convert::to_duration;
mod date;
mod date_time;
mod duration;
mod fields;
mod instant;
mod month_day;
mod now;
mod options;
mod time;
mod year_month;
mod zoned;

use temporal_rs::provider::COMPILED_TZ_PROVIDER;
use temporal_rs::{
    Calendar, Duration, Instant, PlainDate, PlainDateTime, PlainMonthDay, PlainTime,
    PlainYearMonth, TemporalError, TimeZone, ZonedDateTime,
};

use crate::cell::{JsCell, KIND_TEMPORAL};
use crate::exec::{Fail, Interp, Val, host};

/// First native id owned by Temporal. Ids are `N_TEMPORAL_BASE + index` into
/// [`TABLE`]; the table is append-only so ids stay stable across snapshots.
pub(crate) const N_TEMPORAL_BASE: u32 = 4096;

/// `Date.prototype.toTemporalInstant` (Temporal §14.9.1) — the one Temporal
/// native that lives on a non-Temporal object.
pub(crate) const N_DATE_TO_TEMPORAL_INSTANT: u32 = N_TEMPORAL_BASE - 1;

/// The internal slots of a Temporal object (Temporal §2–§10: `[[EpochNanoseconds]]`,
/// `[[ISODate]]`, `[[Time]]`, `[[Calendar]]`, `[[TimeZone]]` and the Duration
/// component slots), held as the `temporal_rs` value that owns them.
#[derive(Debug, Clone)]
pub(crate) enum TemporalSlot {
    Instant(Instant),
    Duration(Duration),
    PlainDate(PlainDate),
    PlainTime(PlainTime),
    PlainDateTime(PlainDateTime),
    PlainYearMonth(PlainYearMonth),
    PlainMonthDay(PlainMonthDay),
    ZonedDateTime(Box<ZonedDateTime>),
}

/// `CreateTemporalDuration` steps 4–13 (Temporal §7.5.17): every slot holds
/// `ℝ(𝔽(component))`, so a component that is not exactly representable as a
/// Number is stored as its nearest double.
#[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
fn float_representable(duration: Duration) -> Duration {
    let narrow = |value: i64| (value as f64) as i64;
    let wide = |value: i128| (value as f64) as i128;
    Duration::new(
        narrow(duration.years()),
        narrow(duration.months()),
        narrow(duration.weeks()),
        narrow(duration.days()),
        narrow(duration.hours()),
        narrow(duration.minutes()),
        narrow(duration.seconds()),
        narrow(duration.milliseconds()),
        wide(duration.microseconds()),
        wide(duration.nanoseconds()),
    )
    .unwrap_or(duration)
}

impl TemporalSlot {
    /// Applies the object-creation normalization of the slot's class.
    fn normalized(self) -> Self {
        match self {
            Self::Duration(duration) => Self::Duration(float_representable(duration)),
            other => other,
        }
    }

    /// Snapshot tag; zero is reserved for "no Temporal slots".
    pub(crate) fn tag(&self) -> u8 {
        self.class() as u8
    }

    pub(crate) fn class(&self) -> Class {
        match self {
            Self::Instant(_) => Class::Instant,
            Self::Duration(_) => Class::Duration,
            Self::PlainDate(_) => Class::PlainDate,
            Self::PlainTime(_) => Class::PlainTime,
            Self::PlainDateTime(_) => Class::PlainDateTime,
            Self::PlainYearMonth(_) => Class::PlainYearMonth,
            Self::PlainMonthDay(_) => Class::PlainMonthDay,
            Self::ZonedDateTime(_) => Class::ZonedDateTime,
        }
    }

    /// Canonical snapshot text: the ISO fields of the slots plus the calendar
    /// and time-zone identifiers, which is exactly what the slots hold.
    pub(crate) fn encode(&self) -> String {
        use temporal_rs::options::DisplayCalendar;
        let time_text = |time: &PlainTime| {
            format!(
                "{},{},{},{},{},{}",
                time.hour(),
                time.minute(),
                time.second(),
                time.millisecond(),
                time.microsecond(),
                time.nanosecond()
            )
        };
        match self {
            Self::Instant(instant) => instant.as_i128().to_string(),
            Self::Duration(d) => format!(
                "{},{},{},{},{},{},{},{},{},{}",
                d.years(),
                d.months(),
                d.weeks(),
                d.days(),
                d.hours(),
                d.minutes(),
                d.seconds(),
                d.milliseconds(),
                d.microseconds(),
                d.nanoseconds()
            ),
            // With the calendar annotation forced on, the RFC 9557 form of a
            // date-like value spells out its full ISO date in every calendar.
            Self::PlainDate(date) => date.to_ixdtf_string(DisplayCalendar::Always),
            Self::PlainTime(time) => time_text(time),
            Self::PlainDateTime(date_time) => format!(
                "{}|{}",
                date_time
                    .to_plain_date()
                    .to_ixdtf_string(DisplayCalendar::Always),
                time_text(&date_time.to_plain_time())
            ),
            Self::PlainYearMonth(year_month) => year_month.to_ixdtf_string(DisplayCalendar::Always),
            Self::PlainMonthDay(month_day) => month_day.to_ixdtf_string(DisplayCalendar::Always),
            Self::ZonedDateTime(zoned) => {
                // A zone held by a live value always has an identifier; an
                // empty one would be rejected by `decode`, never mis-restored.
                let zone = zoned
                    .time_zone()
                    .identifier_with_provider(&*COMPILED_TZ_PROVIDER)
                    .unwrap_or_default();
                format!(
                    "{}|{}|{}",
                    zoned.epoch_nanoseconds().as_i128(),
                    zone,
                    zoned.calendar().identifier()
                )
            }
        }
    }

    /// Inverse of [`Self::encode`]; `None` for a corrupt image.
    pub(crate) fn decode(tag: u8, text: &str) -> Option<Self> {
        fn time(text: &str) -> Option<PlainTime> {
            let mut parts = text.split(',');
            let mut next = || parts.next();
            PlainTime::try_new(
                next()?.parse().ok()?,
                next()?.parse().ok()?,
                next()?.parse().ok()?,
                next()?.parse().ok()?,
                next()?.parse().ok()?,
                next()?.parse().ok()?,
            )
            .ok()
        }
        /// Splits `YYYY-MM-DD[u-ca=id]` into its ISO fields and calendar.
        fn iso_date(text: &str) -> Option<(i32, u8, u8, Calendar)> {
            let (date, annotation) = text.split_once("[u-ca=")?;
            let calendar =
                Calendar::try_from_utf8(annotation.strip_suffix(']')?.as_bytes()).ok()?;
            let mut parts = date.rsplitn(3, '-');
            let day = parts.next()?.parse().ok()?;
            let month = parts.next()?.parse().ok()?;
            let year = parts.next()?.parse().ok()?;
            Some((year, month, day, calendar))
        }
        match tag {
            1 => Instant::try_new(text.parse().ok()?).ok().map(Self::Instant),
            2 => {
                let mut parts = text.split(',');
                let mut next = || parts.next();
                let duration = Duration::new(
                    next()?.parse().ok()?,
                    next()?.parse().ok()?,
                    next()?.parse().ok()?,
                    next()?.parse().ok()?,
                    next()?.parse().ok()?,
                    next()?.parse().ok()?,
                    next()?.parse().ok()?,
                    next()?.parse().ok()?,
                    next()?.parse().ok()?,
                    next()?.parse().ok()?,
                )
                .ok()?;
                Some(Self::Duration(duration))
            }
            3 => {
                let (year, month, day, calendar) = iso_date(text)?;
                PlainDate::try_new(year, month, day, calendar)
                    .ok()
                    .map(Self::PlainDate)
            }
            4 => time(text).map(Self::PlainTime),
            5 => {
                let (date, time_text) = text.split_once('|')?;
                let (year, month, day, calendar) = iso_date(date)?;
                let date = PlainDate::try_new(year, month, day, calendar).ok()?;
                PlainDateTime::from_date_and_time(date, time(time_text)?)
                    .ok()
                    .map(Self::PlainDateTime)
            }
            6 => {
                let (year, month, day, calendar) = iso_date(text)?;
                PlainYearMonth::try_new(year, month, Some(day), calendar)
                    .ok()
                    .map(Self::PlainYearMonth)
            }
            7 => {
                let (year, month, day, calendar) = iso_date(text)?;
                PlainMonthDay::new_with_overflow(
                    month,
                    day,
                    calendar,
                    temporal_rs::options::Overflow::Reject,
                    Some(year),
                )
                .ok()
                .map(Self::PlainMonthDay)
            }
            8 => {
                let mut parts = text.splitn(3, '|');
                let nanos: i128 = parts.next()?.parse().ok()?;
                let zone = TimeZone::try_from_identifier_str_with_provider(
                    parts.next()?,
                    &*COMPILED_TZ_PROVIDER,
                )
                .ok()?;
                let calendar = Calendar::try_from_utf8(parts.next()?.as_bytes()).ok()?;
                ZonedDateTime::try_new_with_provider(nanos, zone, calendar, &*COMPILED_TZ_PROVIDER)
                    .ok()
                    .map(|zoned| Self::ZonedDateTime(Box::new(zoned)))
            }
            _ => None,
        }
    }
}

/// The ECMA-402 Temporal bridge view of a Temporal value: the epoch
/// milliseconds of its ISO date-time — at noon for the date-only kinds, on the
/// Unix epoch for `PlainTime` — and the value's calendar.
#[derive(Clone, Copy)]
pub(crate) struct DateTimeFormatValue {
    pub(crate) kind: Class,
    pub(crate) epoch_ms: f64,
    /// The value's calendar identifier; absent for values without a calendar.
    pub(crate) calendar: Option<&'static str>,
}

impl TemporalSlot {
    /// The canonical identifier of the value's time zone, for the `Intl`
    /// integration's `[[TimeZone]]`; `None` for values without a zone.
    pub(crate) fn time_zone_identifier(&self) -> Option<String> {
        match self {
            Self::ZonedDateTime(zoned) => zoned
                .time_zone()
                .identifier_with_provider(&*COMPILED_TZ_PROVIDER)
                .ok(),
            _ => None,
        }
    }
}

impl DateTimeFormatValue {
    /// Whether the value is a Temporal plain type, whose components are
    /// formatted without time-zone conversion (`[[IsPlain]]`).
    pub(crate) fn is_plain(self) -> bool {
        !matches!(self.kind, Class::Instant | Class::ZonedDateTime)
    }

    fn new(kind: Class, nanoseconds: i128, calendar: Option<&'static str>) -> Self {
        Self {
            kind,
            epoch_ms: nanoseconds_to_milliseconds(nanoseconds),
            calendar,
        }
    }
}

/// Epoch nanoseconds to epoch milliseconds, flooring like the Temporal
/// bridge's `epochNsToMs(..., floor)` so the fractional sub-millisecond part
/// never rounds into the next day. The result is far below 2^53.
#[expect(
    clippy::cast_precision_loss,
    reason = "epoch milliseconds stay within the Temporal instant range, below 2^53"
)]
fn nanoseconds_to_milliseconds(nanoseconds: i128) -> f64 {
    (nanoseconds.div_euclid(1_000_000)) as f64
}

impl TemporalSlot {
    /// The `Intl.DateTimeFormat` view of this value, or `None` for a
    /// `Temporal.Duration`, which is not formattable.
    pub(crate) fn date_time_format_value(&self) -> Option<DateTimeFormatValue> {
        let calendar = |calendar: &temporal_rs::Calendar| Some(calendar.identifier());
        let value = match self {
            Self::Instant(instant) => {
                DateTimeFormatValue::new(Class::Instant, instant.as_i128(), None)
            }
            Self::ZonedDateTime(zoned) => DateTimeFormatValue::new(
                Class::ZonedDateTime,
                zoned.epoch_nanoseconds().as_i128(),
                calendar(zoned.calendar()),
            ),
            Self::PlainDate(date) => DateTimeFormatValue::new(
                Class::PlainDate,
                date.epoch_ns_for_utc().as_i128(),
                calendar(date.calendar()),
            ),
            Self::PlainTime(time) => {
                DateTimeFormatValue::new(Class::PlainTime, time.epoch_ns_for_utc().as_i128(), None)
            }
            Self::PlainDateTime(date_time) => DateTimeFormatValue::new(
                Class::PlainDateTime,
                date_time.epoch_ns_for_utc().as_i128(),
                calendar(date_time.calendar()),
            ),
            Self::PlainYearMonth(year_month) => DateTimeFormatValue::new(
                Class::PlainYearMonth,
                year_month.epoch_ns_for_utc().as_i128(),
                Some(year_month.calendar_id()),
            ),
            Self::PlainMonthDay(month_day) => DateTimeFormatValue::new(
                Class::PlainMonthDay,
                month_day.epoch_ns_for_utc().as_i128(),
                Some(month_day.calendar_id()),
            ),
            Self::Duration(_) => return None,
        };
        Some(value)
    }
}

/// The Temporal object a native belongs to. The discriminants of the value
/// classes double as snapshot tags, so they are part of the image format.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Class {
    Instant = 1,
    Duration = 2,
    PlainDate = 3,
    PlainTime = 4,
    PlainDateTime = 5,
    PlainYearMonth = 6,
    PlainMonthDay = 7,
    ZonedDateTime = 8,
    Now = 9,
}

impl Class {
    /// Every value class, in `Temporal` namespace property order (Temporal §1.2).
    pub(crate) const VALUE_CLASSES: [Self; 8] = [
        Self::Instant,
        Self::PlainDateTime,
        Self::PlainDate,
        Self::PlainTime,
        Self::PlainYearMonth,
        Self::PlainMonthDay,
        Self::Duration,
        Self::ZonedDateTime,
    ];

    /// Whether `iso8601` is an alias of the format's calendar for this type:
    /// the types whose ISO fields map unambiguously onto any calendar. A
    /// `PlainYearMonth` or `PlainMonthDay` has no such mapping, so its
    /// calendar must match the format's exactly.
    pub(crate) fn has_iso_alias(self) -> bool {
        matches!(
            self,
            Self::PlainDate | Self::PlainDateTime | Self::ZonedDateTime
        )
    }

    /// The constructor name, also the tail of the `@@toStringTag`.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Instant => "Instant",
            Self::Duration => "Duration",
            Self::PlainDate => "PlainDate",
            Self::PlainTime => "PlainTime",
            Self::PlainDateTime => "PlainDateTime",
            Self::PlainYearMonth => "PlainYearMonth",
            Self::PlainMonthDay => "PlainMonthDay",
            Self::ZonedDateTime => "ZonedDateTime",
            Self::Now => "Now",
        }
    }
}

/// Where a native is installed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Place {
    /// The constructor itself.
    Ctor,
    /// A function property of the constructor (or of `Temporal.Now`).
    Static,
    /// A prototype accessor getter.
    Getter,
    /// A prototype method.
    Method,
}

/// One Temporal native function.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Entry {
    pub class: Class,
    pub place: Place,
    pub name: &'static str,
    pub length: u32,
}

const fn ctor(class: Class, name: &'static str, length: u32) -> Entry {
    Entry {
        class,
        place: Place::Ctor,
        name,
        length,
    }
}

const fn stat(class: Class, name: &'static str, length: u32) -> Entry {
    Entry {
        class,
        place: Place::Static,
        name,
        length,
    }
}

const fn get(class: Class, name: &'static str) -> Entry {
    Entry {
        class,
        place: Place::Getter,
        name,
        length: 0,
    }
}

const fn method(class: Class, name: &'static str, length: u32) -> Entry {
    Entry {
        class,
        place: Place::Method,
        name,
        length,
    }
}

mod table;
pub(crate) use table::TABLE;

/// Whether `id` is a Temporal native.
pub(crate) fn owns(id: u32) -> bool {
    id == N_DATE_TO_TEMPORAL_INSTANT
        || id
            .checked_sub(N_TEMPORAL_BASE)
            .is_some_and(|index| (index as usize) < TABLE.len())
}

/// Everything a Temporal native receives.
pub(crate) struct Call<'a, 'gc> {
    pub callee: Val<'gc>,
    pub this: Val<'gc>,
    pub args: &'a [Val<'gc>],
    pub new_target: Val<'gc>,
    pub construct: bool,
}

impl<'gc> Call<'_, 'gc> {
    pub(crate) fn arg(&self, index: usize) -> Val<'gc> {
        self.args.get(index).copied().unwrap_or_else(Val::undef)
    }
}

/// Dispatches a Temporal native by id.
pub(crate) fn call<'gc>(
    vm: &mut Interp<'gc>,
    id: u32,
    call: &Call<'_, 'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    if id == N_DATE_TO_TEMPORAL_INSTANT {
        return instant::from_date(vm, call);
    }
    let entry = id
        .checked_sub(N_TEMPORAL_BASE)
        .and_then(|index| TABLE.get(index as usize))
        .ok_or_else(|| host("unknown Temporal native id"))?;
    match entry.class {
        Class::Instant => instant::call(vm, entry, call),
        Class::Duration => duration::call(vm, entry, call),
        Class::PlainDate => date::call(vm, entry, call),
        Class::PlainTime => time::call(vm, entry, call),
        Class::PlainDateTime => date_time::call(vm, entry, call),
        Class::PlainYearMonth => year_month::call(vm, entry, call),
        Class::PlainMonthDay => month_day::call(vm, entry, call),
        Class::ZonedDateTime => zoned::call(vm, entry, call),
        Class::Now => now::call(vm, entry, call),
    }
}

/// A table entry that no class dispatcher recognizes. The table and the
/// dispatchers are maintained together, so this is an engine invariant
/// failure rather than a script-visible condition.
pub(crate) fn unknown<'gc>(entry: &Entry) -> Fail<'gc> {
    host(format!(
        "Temporal.{}: no dispatcher for {:?} `{}`",
        entry.class.name(),
        entry.place,
        entry.name
    ))
}

/// Converts a `temporal_rs` failure into the ECMAScript exception the
/// Temporal specification assigns to it: every parse and validity failure is
/// a `RangeError`, every wrong-type failure a `TypeError`.
pub(crate) fn fail<'gc>(vm: &mut Interp<'gc>, error: TemporalError) -> Fail<'gc> {
    use temporal_rs::error::ErrorKind;
    let message = error.to_string();
    match error.kind() {
        ErrorKind::Type => vm.type_error(&message),
        ErrorKind::Assert => host(format!("temporal_rs invariant failure: {message}")),
        _ => vm.range_error(&message),
    }
}

/// Maps a `temporal_rs` result through [`fail`].
pub(crate) fn ok<'gc, T>(
    vm: &mut Interp<'gc>,
    result: Result<T, TemporalError>,
) -> Result<T, Fail<'gc>> {
    result.map_err(|error| fail(vm, error))
}

/// The Temporal internal slots of `value`, if it is a Temporal object.
pub(crate) fn slot_of<'gc>(
    vm: &Interp<'gc>,
    value: Val<'gc>,
) -> Result<Option<TemporalSlot>, Fail<'gc>> {
    let Some(cell) = value.cell() else {
        return Ok(None);
    };
    vm.temporal_slot(cell)
}

/// Allocates a Temporal object holding `slot` with the realm intrinsic
/// prototype for its class (`CreateTemporal*` with the default NewTarget).
pub(crate) fn create<'gc>(
    vm: &mut Interp<'gc>,
    call: &Call<'_, 'gc>,
    slot: TemporalSlot,
) -> Result<Val<'gc>, Fail<'gc>> {
    let slot = slot.normalized();
    let proto = vm.temporal_intrinsic(call.callee, slot.class().name())?;
    let cell = vm.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_TEMPORAL);
        cell.set_proto(token.field(proto));
        cell.extra_mut().set_temporal(Some(Box::new(slot)));
        cell
    })?;
    Ok(Val::from_cell(cell))
}

/// `OrdinaryCreateFromConstructor(NewTarget, "%Temporal.X.prototype%")`
/// (ECMA-262 §10.1.13) followed by slot initialization. The prototype lookup
/// on NewTarget is observable and happens before the object exists.
pub(crate) fn create_from_ctor<'gc>(
    vm: &mut Interp<'gc>,
    call: &Call<'_, 'gc>,
    slot: TemporalSlot,
) -> Result<Val<'gc>, Fail<'gc>> {
    let slot = slot.normalized();
    let class = slot.class();
    let proto = vm.get_str(call.new_target, "prototype")?;
    let proto_cell = if vm.is_object(proto)? {
        proto.cell()
    } else {
        // GetPrototypeFromConstructor step 4: fall back to the intrinsic of
        // NewTarget's realm (ECMA-262 §10.1.14).
        None
    };
    let proto_cell = match proto_cell {
        Some(cell) => cell,
        None => vm.temporal_intrinsic(call.new_target, class.name())?,
    };
    let cell = vm.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_TEMPORAL);
        cell.set_proto(token.field(proto_cell));
        cell.extra_mut().set_temporal(Some(Box::new(slot)));
        cell
    })?;
    Ok(Val::from_cell(cell))
}

/// Constructors throw a `TypeError` when called without `new`
/// (step 1 of every Temporal constructor).
pub(crate) fn require_new<'gc>(
    vm: &mut Interp<'gc>,
    call: &Call<'_, 'gc>,
    name: &str,
) -> Result<(), Fail<'gc>> {
    if call.construct && !vm.is_undefined(call.new_target) {
        Ok(())
    } else {
        Err(vm.type_error(&format!("Temporal.{name} constructor requires 'new'")))
    }
}

/// The shared `toLocaleString` body of the Temporal value types (ECMA-402
/// Temporal integration): the value formats through `Intl.DateTimeFormat`,
/// or through `Intl.DurationFormat` for a duration.
pub(crate) fn locale_string<'gc>(
    vm: &mut Interp<'gc>,
    value: TemporalSlot,
    locales: Val<'gc>,
    options: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    crate::intl::datetime::temporal_to_locale_string(vm, &value, locales, options)
}

/// The shared `valueOf` body: Temporal objects never convert to primitives
/// implicitly (e.g. Temporal §4.3.21).
pub(crate) fn value_of<'gc>(vm: &mut Interp<'gc>, class: Class) -> Fail<'gc> {
    vm.type_error(&format!(
        "Temporal.{}.prototype.valueOf: use compare() or equals() to compare Temporal values",
        class.name()
    ))
}

/// The brand-check failure for a method called on the wrong receiver
/// (`RequireInternalSlot`, ECMA-262 §10.1.15).
pub(crate) fn bad_receiver<'gc>(vm: &mut Interp<'gc>, entry: &Entry) -> Fail<'gc> {
    vm.type_error(&format!(
        "Temporal.{}.prototype.{} called on an incompatible receiver",
        entry.class.name(),
        entry.name
    ))
}
