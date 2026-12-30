//! Separate ToDateTimeFormattable from field conversion. Range operations
//! coerce both arguments and compare their kinds before TimeClip.
use super::*;
use js_runtime::object::TemporalValue as Temporal;
use temporal_rs::{provider::COMPILED_TZ_PROVIDER, Calendar, Instant, PlainDateTime, TimeZone};

pub(super) enum Input {
    Milliseconds(f64),
    Temporal(Temporal),
}

fn error(e: temporal_rs::TemporalError) -> InterpError {
    InterpError::Throw(temporal_error_value(e))
}

pub(super) fn time_zone(name: &str) -> Result<TimeZone> {
    if !name.is_ascii() {
        return Err(range_error("Invalid time zone name"));
    }
    TimeZone::try_from_identifier_str_with_provider(name, &*COMPILED_TZ_PROVIDER).map_err(error)
}

pub(super) fn identifier(zone: &TimeZone) -> Result<String> {
    zone.identifier_with_provider(&*COMPILED_TZ_PROVIDER)
        .map_err(error)
}

fn slot_of(value: &Value) -> Option<Temporal> {
    crate::interp::obj_as_object(value).and_then(|o| o.borrow().temporal().cloned())
}

impl Input {
    pub(super) fn read(vm: &mut Interpreter, m: &BytecodeGraph<'_>, value: Value) -> Result<Self> {
        if let Some(t) = slot_of(&value).filter(|t| !matches!(t, Temporal::Duration(_))) {
            return Ok(Self::Temporal(t));
        }
        let ms = if value.is_undefined() {
            temporal_now_instant()?.as_i128().div_euclid(1_000_000) as f64
        } else {
            to_number(vm, m, value)?
        };
        Ok(Self::Milliseconds(ms))
    }

    pub(super) fn receiver(value: &Value, id: u16) -> Result<Self> {
        let obj = slot_of(value).ok_or_else(|| type_error("Invalid Temporal receiver"))?;
        let expected = match obj {
            Temporal::PlainDate(_) => TEMPORAL_PLAIN_DATE_TO_LOCALE_STRING,
            Temporal::PlainYearMonth(_) => TEMPORAL_PLAIN_YEAR_MONTH_TO_LOCALE_STRING,
            Temporal::PlainMonthDay(_) => TEMPORAL_PLAIN_MONTH_DAY_TO_LOCALE_STRING,
            Temporal::PlainDateTime(_) => TEMPORAL_PLAIN_DATE_TIME_TO_LOCALE_STRING,
            Temporal::PlainTime(_) => TEMPORAL_PLAIN_TIME_TO_LOCALE_STRING,
            Temporal::Instant(_) => TEMPORAL_INSTANT_TO_LOCALE_STRING,
            Temporal::ZonedDateTime(_) => TEMPORAL_ZONED_DATE_TIME_TO_LOCALE_STRING,
            Temporal::Duration(_) => return Err(type_error("Invalid Temporal receiver")),
        };
        if id != expected {
            return Err(type_error("Invalid Temporal receiver"));
        }
        Ok(Self::Temporal(obj))
    }

    pub(super) fn kind(&self) -> Kind {
        match self {
            Self::Milliseconds(_) => Kind::Legacy,
            Self::Temporal(t) => match t {
                Temporal::PlainDate(_) => Kind::Date,
                Temporal::PlainYearMonth(_) => Kind::YearMonth,
                Temporal::PlainMonthDay(_) => Kind::MonthDay,
                Temporal::PlainDateTime(_) => Kind::DateTime,
                Temporal::PlainTime(_) => Kind::Time,
                Temporal::Instant(_) => Kind::Instant,
                Temporal::ZonedDateTime(_) => Kind::Zoned,
                Temporal::Duration(_) => unreachable!(),
            },
        }
    }

    pub(super) fn zone(&self) -> Result<Option<String>> {
        match self {
            Self::Temporal(Temporal::ZonedDateTime(z)) => identifier(z.time_zone()).map(Some),
            _ => Ok(None),
        }
    }

    pub(super) fn fields(&self, d: &IntlData) -> Result<Fields> {
        let calendar = Calendar::try_from_utf8(d.get("calendar").as_bytes()).map_err(error)?;
        let checked = |c: &Calendar| -> Result<()> {
            if c.identifier() != calendar.identifier()
                && (!c.is_iso() || matches!(self.kind(), Kind::YearMonth | Kind::MonthDay))
            {
                return Err(range_error(
                    "Temporal calendar does not match the formatter",
                ));
            }
            Ok(())
        };
        // Plain values already contain wall-clock fields. Converting them to
        // instants would move dates at time-zone transitions and clip valid
        // Temporal values near the edges of the Date range.
        match self {
            Self::Milliseconds(ms) => {
                if !ms.is_finite() || ms.abs() > 8.64e15 {
                    return Err(range_error("Invalid time value"));
                }
                let instant = Instant::from_epoch_milliseconds(*ms as i64).map_err(error)?;
                Fields::instant(&instant, d, calendar)
            }
            Self::Temporal(t) => match t {
                Temporal::PlainTime(time) => Ok(Fields {
                    hour: time.hour(),
                    minute: time.minute(),
                    second: time.second(),
                    ms: time.millisecond(),
                    ..Default::default()
                }),
                Temporal::PlainYearMonth(ym) => {
                    checked(ym.calendar())?;
                    Ok(Fields {
                        year: ym.year(),
                        era_year: ym.era_year(),
                        era: ym.era().map(|v| v.to_string()).unwrap_or_default(),
                        month: ym.month(),
                        code: ym.month_code().as_str().into(),
                        leap: ym.in_leap_year(),
                        ..Default::default()
                    })
                }
                Temporal::PlainMonthDay(md) => {
                    checked(md.calendar())?;
                    let code = md.month_code();
                    Ok(Fields {
                        month: code.as_str()[1..3].parse().unwrap(),
                        code: code.as_str().into(),
                        day: md.day(),
                        ..Default::default()
                    })
                }
                Temporal::PlainDate(date) => {
                    checked(date.calendar())?;
                    Ok(Fields::date(&date.with_calendar(calendar)))
                }
                Temporal::PlainDateTime(dt) => {
                    checked(dt.calendar())?;
                    Ok(Fields::plain(&dt.with_calendar(calendar)))
                }
                Temporal::Instant(instant) => Fields::instant(instant, d, calendar),
                Temporal::ZonedDateTime(z) => {
                    checked(z.calendar())?;
                    Fields::instant(&z.to_instant(), d, calendar)
                }
                Temporal::Duration(_) => unreachable!(),
            },
        }
    }
}

#[derive(Default)]
pub(super) struct Fields {
    pub year: i32,
    pub era_year: Option<i32>,
    pub era: String,
    pub leap: bool,
    pub month: u8,
    pub code: String,
    pub day: u8,
    pub weekday: u16,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
    pub ms: u16,
    pub offset: i64,
    pub daylight: bool,
}
impl Fields {
    fn date(dt: &temporal_rs::PlainDate) -> Self {
        Self {
            year: dt.year(),
            era_year: dt.era_year(),
            era: dt.era().map(|v| v.to_string()).unwrap_or_default(),
            leap: dt.in_leap_year(),
            month: dt.month(),
            code: dt.month_code().as_str().into(),
            day: dt.day(),
            weekday: dt.day_of_week(),
            ..Self::default()
        }
    }
    fn plain(dt: &PlainDateTime) -> Self {
        Self {
            hour: dt.hour(),
            minute: dt.minute(),
            second: dt.second(),
            ms: dt.millisecond(),
            ..Self::date(&dt.to_plain_date())
        }
    }
    fn instant(instant: &Instant, d: &IntlData, calendar: Calendar) -> Result<Self> {
        let zone = time_zone(d.get("timeZone"))?;
        let z = instant
            .to_zoned_date_time_iso_with_provider(zone, &*COMPILED_TZ_PROVIDER)
            .map_err(error)?;
        let mut f = Self::plain(&z.to_plain_date_time().with_calendar(calendar));
        f.offset = z.offset_nanoseconds() / 1_000_000_000;
        if matches!(zone, TimeZone::IanaIdentifier(_))
            && (!d.get("timeZoneName").is_empty() || matches!(d.get("timeStyle"), "full" | "long"))
        {
            // The provider exposes offsets. Compare the opposite season for
            // choosing between CLDR standard and daylight display names.
            use temporal_rs::provider::TimeZoneProvider;
            if let TimeZone::IanaIdentifier(id) = zone {
                let half = 182 * 86_400_000_000_000i128;
                let then = instant.as_i128() + if f.month <= 6 { half } else { -half };
                if let Ok(offset) =
                    COMPILED_TZ_PROVIDER.transition_nanoseconds_for_utc_epoch_nanoseconds(id, then)
                {
                    f.daylight = f.offset > offset.0;
                }
            }
        }
        Ok(f)
    }
}
