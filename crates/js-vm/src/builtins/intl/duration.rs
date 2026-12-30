//! Intl.DurationFormat. Digital fields form one list element, retaining
//! each number part's unit. Subseconds are combined before rounding.
use super::*;
use fixed_decimal::{Decimal, Sign};
use number::{Mathematical, Part};

const UNITS: [(&str, &str); 10] = [
    ("years", "yearsDisplay"),
    ("months", "monthsDisplay"),
    ("weeks", "weeksDisplay"),
    ("days", "daysDisplay"),
    ("hours", "hoursDisplay"),
    ("minutes", "minutesDisplay"),
    ("seconds", "secondsDisplay"),
    ("milliseconds", "millisecondsDisplay"),
    ("microseconds", "microsecondsDisplay"),
    ("nanoseconds", "nanosecondsDisplay"),
];

pub(super) fn install(realm: &mut Realm, intl: &JsObject) {
    install_class(
        realm,
        intl,
        "DurationFormat",
        INTL_DURATION_CTOR,
        0,
        &[
            ("resolvedOptions", INTL_DURATION_OPTIONS, 0),
            ("format", INTL_DURATION_FORMAT, 1),
            ("formatToParts", INTL_DURATION_PARTS, 1),
        ],
        &[],
    );
}

fn numeric(s: &str) -> bool {
    matches!(s, "2-digit" | "numeric")
}

fn settings(vm: &mut Interpreter, m: &BytecodeGraph<'_>, args: &[Value]) -> Result<IntlData> {
    let (base, loc, opts) = locale::options(vm, m, args, false)?;
    let ns = number::numbering(vm, m, &opts, &loc)?;
    let style = option(
        vm,
        m,
        &opts,
        "style",
        &["long", "short", "narrow", "digital"],
    )?
    .unwrap_or_else(|| "short".into());
    let locale = locale::with_extensions(base, &loc, &[("nu", &ns)]);
    let mut d = IntlData::new("DurationFormat", locale);
    d.options
        .extend([("numberingSystem", ns), ("style", style.clone())]);
    let mut preceding_numeric = false;
    for (index, (unit, display)) in UNITS.into_iter().enumerate() {
        let choices: &[&str] = match index {
            0..=3 => &["long", "short", "narrow"],
            4..=6 => &["long", "short", "narrow", "numeric", "2-digit"],
            _ => &["long", "short", "narrow", "numeric"],
        };
        let explicit = option(vm, m, &opts, unit, choices)?;
        let show = explicit.is_some() || (style == "digital" && (4..=6).contains(&index));
        let mut unit_style = explicit.unwrap_or_else(|| {
            if preceding_numeric || (style == "digital" && index >= 4) {
                "numeric".into()
            } else if style == "digital" {
                "short".into()
            } else {
                style.clone()
            }
        });
        let fractional = index >= 7 && numeric(&unit_style);
        let visibility = option(vm, m, &opts, display, &["always", "auto"])?.unwrap_or_else(|| {
            if show && !fractional {
                "always".into()
            } else {
                "auto".into()
            }
        });
        if (preceding_numeric && !numeric(&unit_style)) || (fractional && visibility == "always") {
            return Err(range_error("Incompatible duration unit styles"));
        }
        if preceding_numeric && index <= 6 {
            unit_style = "2-digit".into();
        }
        preceding_numeric = numeric(&unit_style);
        d.options
            .extend([(unit, unit_style), (display, visibility)]);
    }
    let fractional = get(vm, m, &opts, "fractionalDigits")?;
    if let Some(n) = integer_option(vm, m, fractional, 0, 9)? {
        d.options.push(("fractionalDigits", n.to_string()));
    }
    Ok(d)
}

pub(super) fn construct(
    vm: &mut Interpreter,
    m: &BytecodeGraph<'_>,
    args: &[Value],
) -> Result<Value> {
    let d = settings(vm, m, args)?;
    Ok(instance(vm, d))
}

fn field_parts(
    d: &IntlData,
    i: usize,
    magnitude: i128,
    scale: i16,
    negative: bool,
) -> Result<Vec<Part>> {
    let unit = UNITS[i].0.trim_end_matches('s');
    let style = d.get(UNITS[i].0);
    let mut number = IntlData::new("NumberFormat", d.locale.clone());
    let fractional = d.get("fractionalDigits");
    let (min, max) = if scale == 0 {
        ("0", "0")
    } else if fractional.is_empty() {
        ("0", "9")
    } else {
        (fractional, fractional)
    };
    number.options.extend([
        ("numberingSystem", d.get("numberingSystem").into()),
        (
            "style",
            if numeric(style) { "decimal" } else { "unit" }.into(),
        ),
        ("unit", unit.into()),
        ("unitDisplay", style.into()),
        (
            "minimumIntegerDigits",
            if style == "2-digit" { "2" } else { "1" }.into(),
        ),
        ("minimumFractionDigits", min.into()),
        ("maximumFractionDigits", max.into()),
        (
            "useGrouping",
            if numeric(style) { "false" } else { "auto" }.into(),
        ),
        ("roundingMode", "trunc".into()),
    ]);
    let mut v = Decimal::from(magnitude);
    v.multiply_pow10(-scale);
    if negative {
        v.set_sign(Sign::Negative);
    }
    let mut parts = number::format(&number, Mathematical::Finite(v))?;
    for part in &mut parts {
        part.unit = Some(unit.into());
    }
    Ok(parts)
}

fn partition(d: &IntlData, v: temporal_rs::Duration) -> Result<Vec<Part>> {
    let fields = [
        i128::from(v.years()),
        i128::from(v.months()),
        i128::from(v.weeks()),
        i128::from(v.days()),
        i128::from(v.hours()),
        i128::from(v.minutes()),
        i128::from(v.seconds()),
        i128::from(v.milliseconds()),
        v.microseconds(),
        v.nanoseconds(),
    ]
    .map(i128::abs);
    let mut negative = v.sign() == temporal_rs::Sign::Negative;
    let mut items: Vec<Vec<Part>> = Vec::new();
    let mut digital = false;
    let table = data::numbers(&d.locale);
    let separator = table
        .get("duration/hms")
        .trim_start_matches(['h', 'H'])
        .split('m')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(":");
    for (i, (unit, display)) in UNITS.into_iter().enumerate() {
        let style = d.get(unit);
        let mut number = fields[i];
        let mut scale = 0;
        if (6..9).contains(&i) && numeric(d.get(UNITS[i + 1].0)) {
            for &value in &fields[i + 1..] {
                number = number * 1000 + value;
                scale += 3;
            }
        }
        let needed = i == 5
            && digital
            && (d.get("secondsDisplay") == "always" || fields[6..].iter().any(|&n| n != 0));
        if number != 0 || needed || d.get(display) == "always" {
            let parts = field_parts(d, i, number, scale, negative)?;
            negative = false;
            if digital {
                let item = items.last_mut().unwrap();
                item.push(Part::literal(separator));
                item.extend(parts);
            } else {
                items.push(parts);
                digital = numeric(style);
            }
        }
        if scale > 0 {
            break;
        }
    }
    let mut list = IntlData::new("ListFormat", d.locale.clone());
    let style = match d.get("style") {
        "digital" => "short",
        other => other,
    };
    list.options
        .extend([("type", "unit".into()), ("style", style.into())]);
    let text: Vec<JsString> = items
        .iter()
        .map(|parts| JsString::from(parts.iter().map(|p| p.value.as_str()).collect::<String>()))
        .collect();
    let mut result = Vec::new();
    let mut it = items.into_iter();
    for (ty, literal) in list::parts(&list, &text)? {
        if ty == "element" {
            result.extend(it.next().unwrap());
        } else {
            result.push(Part::literal(literal.as_str()));
        }
    }
    Ok(result)
}

pub(crate) fn temporal_duration_string(
    vm: &mut Interpreter,
    m: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<Value> {
    let duration = temporal_duration_value(this)?;
    let data = settings(vm, m, args)?;
    Ok(number::finish(vm, partition(&data, duration)?, false))
}

pub(super) fn dispatch(
    vm: &mut Interpreter,
    m: &BytecodeGraph<'_>,
    id: u16,
    this: &Value,
    args: &[Value],
) -> Result<Value> {
    let d = brand(this, "DurationFormat")?;
    if id == INTL_DURATION_OPTIONS {
        let keys = d.options.iter().map(|(k, _)| *k).collect::<Vec<_>>();
        return Ok(resolved(vm, &d, &keys, None));
    }
    let value = to_temporal_duration(vm, m, arg(args, 0))?;
    Ok(number::finish(
        vm,
        partition(&d, value)?,
        id == INTL_DURATION_PARTS,
    ))
}
