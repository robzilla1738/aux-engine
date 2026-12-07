//! `Temporal.Now` (Temporal §2) and its host hooks.

use temporal_rs::host::{HostClock, HostHooks, HostTimeZone};
use temporal_rs::now::Now;
use temporal_rs::provider::{COMPILED_TZ_PROVIDER, TimeZoneProvider};
use temporal_rs::unix_time::EpochNanoseconds;
use temporal_rs::{TemporalResult, TimeZone};

use super::convert::string;
use super::fields::{time_zone_id, to_time_zone};
use super::{Call, Entry, Place, TemporalSlot, create, ok, unknown};
use crate::exec::{Fail, Interp, Val};

/// The engine's host hooks: the system wall clock and the host time zone,
/// resolved through the same chain `Date` uses for local time (the `TZ`
/// environment variable, then the `/etc/localtime` link).
struct Host;

impl HostClock for Host {
    /// `SystemUTCEpochNanoseconds` (Temporal §2.3.2).
    fn get_host_epoch_nanoseconds(&self) -> TemporalResult<EpochNanoseconds> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
        let nanos = i128::try_from(now.as_nanos()).unwrap_or(i128::MAX);
        Ok(EpochNanoseconds::from(nanos))
    }
}

/// The IANA name the host is configured with, if it names one.
fn host_zone_name() -> Option<String> {
    if let Ok(tz) = std::env::var("TZ") {
        let tz = tz.strip_prefix(':').unwrap_or(&tz);
        if !tz.is_empty() && !tz.starts_with('/') {
            return Some(tz.to_owned());
        }
    }
    let target = std::fs::read_link("/etc/localtime").ok()?;
    let target = target.to_str()?;
    let (_, name) = target.split_once("zoneinfo/")?;
    Some(name.to_owned())
}

impl HostTimeZone for Host {
    /// `SystemTimeZoneIdentifier` (Temporal §11.1.3 / ECMA-262 §21.4.1.24):
    /// the host zone when it is a known identifier, otherwise `"UTC"`.
    fn get_host_time_zone(
        &self,
        provider: &(impl TimeZoneProvider + ?Sized),
    ) -> TemporalResult<TimeZone> {
        let zone = host_zone_name()
            .and_then(|name| TimeZone::try_from_identifier_str_with_provider(&name, provider).ok());
        Ok(zone.unwrap_or_else(TimeZone::utc))
    }
}

impl HostHooks for Host {}

/// The optional `temporalTimeZoneLike` argument: `undefined` selects the
/// system time zone.
fn zone_arg<'gc>(vm: &mut Interp<'gc>, value: Val<'gc>) -> Result<Option<TimeZone>, Fail<'gc>> {
    if vm.is_undefined(value) {
        Ok(None)
    } else {
        to_time_zone(vm, value).map(Some)
    }
}

pub(crate) fn call<'gc>(
    vm: &mut Interp<'gc>,
    entry: &Entry,
    call: &Call<'_, 'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let provider = &*COMPILED_TZ_PROVIDER;
    let now = Now::new(Host);
    match (entry.place, entry.name) {
        (Place::Static, "timeZoneId") => {
            let zone = now.time_zone_with_provider(provider);
            let zone = ok(vm, zone)?;
            let identifier = time_zone_id(vm, &zone)?;
            string(vm, &identifier)
        }
        (Place::Static, "instant") => {
            let instant = now.instant();
            let instant = ok(vm, instant)?;
            create(vm, call, TemporalSlot::Instant(instant))
        }
        (Place::Static, "plainDateTimeISO") => {
            let zone = zone_arg(vm, call.arg(0))?;
            let result = now.plain_date_time_iso_with_provider(zone, provider);
            let result = ok(vm, result)?;
            create(vm, call, TemporalSlot::PlainDateTime(result))
        }
        (Place::Static, "zonedDateTimeISO") => {
            let zone = zone_arg(vm, call.arg(0))?;
            let result = now.zoned_date_time_iso_with_provider(zone, provider);
            let result = ok(vm, result)?;
            create(vm, call, TemporalSlot::ZonedDateTime(Box::new(result)))
        }
        (Place::Static, "plainDateISO") => {
            let zone = zone_arg(vm, call.arg(0))?;
            let result = now.plain_date_iso_with_provider(zone, provider);
            let result = ok(vm, result)?;
            create(vm, call, TemporalSlot::PlainDate(result))
        }
        (Place::Static, "plainTimeISO") => {
            let zone = zone_arg(vm, call.arg(0))?;
            let result = now.plain_time_iso_with_provider(zone, provider);
            let result = ok(vm, result)?;
            create(vm, call, TemporalSlot::PlainTime(result))
        }
        _ => Err(unknown(entry)),
    }
}
