//! Read each JS option once, before projecting the stored request onto the
//! fields available for a particular Date or Temporal value.
use super::*;

const CYCLES: &[&str] = &["h11", "h12", "h23", "h24"];
const STYLE: &[&str] = &["full", "long", "medium", "short"];
const TEXT: &[&str] = &["narrow", "short", "long"];
const NUMERIC: &[&str] = &["numeric", "2-digit"];
const MONTH: &[&str] = &["numeric", "2-digit", "narrow", "short", "long"];
const ZONE: &[&str] = &[
    "short",
    "long",
    "shortOffset",
    "longOffset",
    "shortGeneric",
    "longGeneric",
];
const COMPONENTS: &[(&str, &[&str])] = &[
    ("weekday", TEXT),
    ("era", TEXT),
    ("year", NUMERIC),
    ("month", MONTH),
    ("day", NUMERIC),
    ("dayPeriod", TEXT),
    ("hour", NUMERIC),
    ("minute", NUMERIC),
    ("second", NUMERIC),
    ("fractionalSecondDigits", &[]),
    ("timeZoneName", ZONE),
];
pub(super) const KEYS: &[&str] = &[
    "calendar",
    "numberingSystem",
    "timeZone",
    "hourCycle",
    "hour12",
    "weekday",
    "era",
    "year",
    "month",
    "day",
    "dayPeriod",
    "hour",
    "minute",
    "second",
    "fractionalSecondDigits",
    "timeZoneName",
    "dateStyle",
    "timeStyle",
];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Kind {
    Legacy,
    Date,
    YearMonth,
    MonthDay,
    Time,
    DateTime,
    Instant,
    Zoned,
}

impl Kind {
    fn date(self) -> bool {
        self != Self::Time
    }
    fn time(self) -> bool {
        !matches!(self, Self::Date | Self::YearMonth | Self::MonthDay)
    }
    fn accepts(self, key: &str) -> bool {
        match key {
            "weekday" => self.date() && !matches!(self, Self::MonthDay | Self::YearMonth),
            "era" | "year" => self.date() && self != Self::MonthDay,
            "month" | "dateStyle" => self.date(),
            "day" => self.date() && self != Self::YearMonth,
            "timeStyle" | "hour" | "minute" | "second" | "dayPeriod" | "fractionalSecondDigits" => {
                self.time()
            }
            "timeZoneName" => matches!(self, Self::Legacy | Self::Instant | Self::Zoned),
            _ => true,
        }
    }
}

pub(super) fn read(
    vm: &mut Interpreter,
    m: &BytecodeGraph<'_>,
    args: &[Value],
    zone: Option<String>,
) -> Result<IntlData> {
    let (base, loc, opts) = locale::options(vm, m, args, true)?;
    let region = locale::maximized(&loc)
        .region
        .map(|r| r.to_string())
        .unwrap_or_else(|| "001".into());
    let cal = option(vm, m, &opts, "calendar", &[])?;
    if cal.as_deref().is_some_and(|v| !locale::valid_type(v)) {
        return Err(range_error("Invalid calendar"));
    }
    let is_calendar = |v: &String| data::contains(data::CALENDARS, v);
    let cal = cal
        .map(|s| {
            let s = s.to_ascii_lowercase();
            data::lookup(&format!("ca/{s}"))
                .map(str::to_owned)
                .unwrap_or(s)
        })
        .filter(is_calendar)
        .or_else(|| locale::keyword(&loc, "ca").filter(is_calendar))
        .unwrap_or_else(|| {
            data::region("calendars", &region)
                .split_ascii_whitespace()
                .find(|v| data::contains(data::CALENDARS, v))
                .unwrap_or("gregory")
                .into()
        });
    let ns = number::numbering(vm, m, &opts, &loc)?;
    let h12 = boolean_option(vm, m, &opts, "hour12")?;
    let hc = option(vm, m, &opts, "hourCycle", CYCLES)?;
    let cycle = match h12 {
        Some(true) if loc.id.language.as_str() == "ja" => "h11".into(),
        Some(true) => "h12".into(),
        Some(false) => "h23".into(),
        None => hc
            .or_else(|| locale::keyword(&loc, "hc").filter(|v| CYCLES.contains(&v.as_str())))
            .unwrap_or_else(|| data::region("hours", &region).into()),
    };
    let mut keys = vec![("ca", cal.as_str())];
    if h12.is_none() {
        keys.push(("hc", cycle.as_str()));
    }
    keys.push(("nu", &ns));
    let locale = locale::with_extensions(base, &loc, &keys);
    let raw = get(vm, m, &opts, "timeZone")?;
    let tz = if raw.is_undefined() {
        zone.unwrap_or_else(|| "UTC".into())
    } else if zone.is_some() {
        return Err(type_error("A ZonedDateTime already has a time zone"));
    } else {
        let name = string(vm, m, raw)?;
        let zone = value::time_zone(&name)?;
        value::identifier(&zone)?
    };
    let mut d = IntlData::new("DateTimeFormat", locale);
    d.options.extend([
        ("calendar", cal),
        ("numberingSystem", ns),
        ("timeZone", tz),
        ("cycle", cycle),
    ]);
    let mut explicit = false;
    for &(key, values) in COMPONENTS {
        let opt = if key == "fractionalSecondDigits" {
            let raw = get(vm, m, &opts, key)?;
            integer_option(vm, m, raw, 1, 3)?.map(|v| v.to_string())
        } else {
            option(vm, m, &opts, key, values)?
        };
        if let Some(v) = opt {
            d.options.push((key, v));
            explicit = true;
        }
    }
    option(vm, m, &opts, "formatMatcher", &["basic", "best fit"])?;
    let date_style = option(vm, m, &opts, "dateStyle", STYLE)?;
    let time_style = option(vm, m, &opts, "timeStyle", STYLE)?;
    if explicit && (date_style.is_some() || time_style.is_some()) {
        return Err(type_error(
            "Date and time style options conflict with individual components",
        ));
    }
    if let Some(v) = date_style {
        d.options.push(("dateStyle", v));
    }
    if let Some(v) = time_style {
        d.options.push(("timeStyle", v));
    }
    Ok(d)
}

fn components(d: &IntlData, kind: Kind) -> bool {
    d.options.iter().any(|&(k, _)| {
        matches!(
            k,
            "weekday"
                | "year"
                | "month"
                | "day"
                | "hour"
                | "minute"
                | "second"
                | "dayPeriod"
                | "fractionalSecondDigits"
                | "dateStyle"
                | "timeStyle"
        ) && kind.accepts(k)
    })
}

/// Date.prototype locale methods use required/defaults independently of
/// the supported fields. Temporal values have a restricted set of fields.
pub(super) fn project(d: &IntlData, kind: Kind, local: bool, defaults: Kind) -> Result<IntlData> {
    let mut result = d.clone();
    let required = if kind == Kind::Legacy && local {
        defaults
    } else {
        kind
    };
    if local
        && ((!required.date() && !d.get("dateStyle").is_empty())
            || (!required.time() && !d.get("timeStyle").is_empty()))
    {
        return Err(type_error("Requested style does not apply to this type"));
    }
    result.options.retain(|(key, _)| kind.accepts(key));
    if !components(d, required) {
        if kind != Kind::Legacy && !local && components(d, Kind::Legacy) {
            return Err(type_error(
                "DateTimeFormat options do not overlap the supplied Temporal type",
            ));
        }
        for key in ["year", "month", "day", "hour", "minute", "second"] {
            if defaults.accepts(key) && result.get(key).is_empty() {
                result.options.push((key, "numeric".into()));
            }
        }
        if kind == Kind::Zoned && result.get("timeZoneName").is_empty() {
            result.options.push(("timeZoneName", "short".into()));
        }
    }
    if matches!(kind, Kind::MonthDay | Kind::YearMonth) && !result.get("dateStyle").is_empty() {
        let style = result.get("dateStyle").to_owned();
        result.options.retain(|(k, _)| *k != "dateStyle");
        result.options.push((
            "month",
            match style.as_str() {
                "short" => "numeric",
                "medium" => "short",
                _ => "long",
            }
            .into(),
        ));
        if kind == Kind::MonthDay {
            result.options.push(("day", "numeric".into()));
        } else {
            result.options.push((
                "year",
                if style == "short" {
                    "2-digit"
                } else {
                    "numeric"
                }
                .into(),
            ));
        }
    }
    if !result.get("hour").is_empty() || !result.get("timeStyle").is_empty() {
        let cycle = result.get("cycle").to_owned();
        result.options.push((
            "hour12",
            matches!(cycle.as_str(), "h11" | "h12").to_string(),
        ));
        result.options.push(("hourCycle", cycle));
    }
    if !kind.accepts("timeZoneName") {
        result.options.push(("plain", "true".into()));
    }
    Ok(result)
}
