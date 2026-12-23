// F&O §10, date/time construction and timezone adjustment.
use super::*;
use exi::DateTime;

pub(super) fn read(
    arg: &Sequence,
    kind: DateTimeKind,
    ctx: &DynamicContext<'_, '_>,
) -> Result<DateTime> {
    match single_atomic(arg, ctx)? {
        Atomic::DateTime(dt) if dt.kind == kind => Ok(dt),
        Atomic::UntypedAtomic(s) => parse_date_time(kind, &s),
        _ => Err(Error::new(ErrorCode::Xpty0004, "wrong temporal type")),
    }
}

pub(super) fn combine(
    date: &Sequence,
    time: &Sequence,
    ctx: &DynamicContext<'_, '_>,
) -> Result<Sequence> {
    if date.is_empty() || time.is_empty() {
        return Ok(Sequence::empty());
    }
    let d = read(date, DateTimeKind::Date, ctx)?;
    let t = read(time, DateTimeKind::Time, ctx)?;
    if matches!((d.tz_minutes,t.tz_minutes),(Some(a),Some(b)) if a!=b) {
        return Err(Error::new(ErrorCode::Forg0008, "inconsistent timezones"));
    }
    Ok(Sequence::from(Atomic::DateTime(DateTime {
        kind: DateTimeKind::DateTime,
        year: d.year,
        month: d.month,
        day: d.day,
        tz_minutes: d.tz_minutes.or(t.tz_minutes),
        ..t
    })))
}

/// The same moment with another offset.
pub(super) fn moved(dt: &DateTime, minutes: i16) -> Result<DateTime> {
    datetime_from_utc_nanos(dt.kind, datetime_to_utc_nanos(dt), Some(minutes))
}

pub(super) fn offset(minutes: i16) -> Result<Sequence> {
    Duration::from_signed_nanos(
        DurationKind::DayTime,
        i128::from(minutes) * 60_000_000_000,
    )
    .map(|d| Sequence::from(Atomic::Duration(d)))
}

pub(super) fn apply(
    local: &str,
    args: &[Sequence],
    ctx: &DynamicContext<'_, '_>,
) -> Result<Sequence> {
    if args[0].is_empty() {
        return Ok(Sequence::empty());
    }
    let kind = match local {
        "timezone-from-date" | "adjust-date-to-timezone" => DateTimeKind::Date,
        "timezone-from-time" | "adjust-time-to-timezone" => DateTimeKind::Time,
        _ => DateTimeKind::DateTime,
    };
    let mut dt = read(&args[0], kind, ctx)?;
    if local.starts_with("timezone-from-") {
        return dt.tz_minutes.map_or_else(|| Ok(Sequence::empty()), offset);
    }
    let tz = match args.get(1) {
        None => Some(0),
        Some(arg) if arg.is_empty() => None,
        Some(arg) => match single_atomic(arg, ctx)? {
            Atomic::Duration(d) if d.kind == DurationKind::DayTime => {
                if d.seconds > 14 * 3600
                    || d.seconds % 60 != 0
                    || d.fraction.is_some()
                {
                    return Err(Error::new(
                        ErrorCode::Fodt0003,
                        "invalid timezone",
                    ));
                }
                let minutes = (d.seconds / 60) as i16;
                Some(if d.negative { -minutes } else { minutes })
            }
            _ => {
                return Err(Error::new(
                    ErrorCode::Xpty0004,
                    "expected dayTimeDuration",
                ));
            }
        },
    };
    if dt.tz_minutes.is_some() && tz.is_some() {
        dt = datetime_from_utc_nanos(kind, datetime_to_utc_nanos(&dt), tz)?;
    } else {
        dt.tz_minutes = tz;
    }
    Ok(Sequence::from(Atomic::DateTime(dt)))
}
