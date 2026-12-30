//! ECMA-402 RelativeTimeFormat.
use super::*;
use number::{Mathematical, Part};

pub(super) fn install(realm: &mut Realm, intl: &JsObject) {
    install_class(
        realm,
        intl,
        "RelativeTimeFormat",
        INTL_RELATIVE_CTOR,
        0,
        &[
            ("resolvedOptions", INTL_RELATIVE_OPTIONS, 0),
            ("format", INTL_RELATIVE_FORMAT, 2),
            ("formatToParts", INTL_RELATIVE_PARTS, 2),
        ],
        &[],
    );
}

pub(super) fn construct(
    vm: &mut Interpreter,
    m: &BytecodeGraph<'_>,
    args: &[Value],
) -> Result<Value> {
    let (base, loc, opts) = locale::options(vm, m, args, true)?;
    let ns = number::numbering(vm, m, &opts, &loc)?;
    let style = option(vm, m, &opts, "style", &["long", "short", "narrow"])?
        .unwrap_or_else(|| "long".into());
    let numeric =
        option(vm, m, &opts, "numeric", &["auto", "always"])?.unwrap_or_else(|| "always".into());
    let locale = locale::with_extensions(base, &loc, &[("nu", &ns)]);
    let mut d = IntlData::new("RelativeTimeFormat", locale);
    d.options.extend([
        ("style", style),
        ("numeric", numeric),
        ("numberingSystem", ns),
    ]);
    digits::set(vm, m, &Value::undefined(), &mut d, (0, 3), false)?;
    Ok(instance(vm, d))
}

fn parts(d: &IntlData, n: f64, unit: &str) -> Result<Vec<Part>> {
    let unit = unit.strip_suffix('s').unwrap_or(unit);
    if !matches!(
        unit,
        "second" | "minute" | "hour" | "day" | "week" | "month" | "quarter" | "year"
    ) {
        return Err(range_error("Invalid relative-time unit"));
    }
    let table = data::numbers(&d.locale);
    let key = if d.get("style") == "long" {
        unit.to_string()
    } else {
        format!("{unit}-{}", d.get("style"))
    };
    if d.get("numeric") == "auto" && n.fract() == 0.0 && n.abs() < 10.0 {
        if let Some(label) = table.find(&format!("r/{key}/{}", n as i32)) {
            return Ok(vec![Part::literal(label)]);
        }
    }
    let dir = if n.is_sign_negative() {
        "past"
    } else {
        "future"
    };
    let mut value = digits::from_float(n.abs())?;
    digits::round(d, &mut value);
    let category = categories::select(categories::rules(&d.locale, "cardinal"), &value, 0);
    let pattern = table
        .find(&format!("r/{key}/{dir}/{category}"))
        .or_else(|| table.find(&format!("r/{key}/{dir}/other")))
        .or_else(|| table.find(&format!("r/{unit}/{dir}/other")))
        .ok_or_else(|| range_error("Relative-time data unavailable"))?;
    let Some((prefix, suffix)) = pattern.split_once("{0}") else {
        return Ok(vec![Part::literal(pattern)]);
    };
    let mut output = Vec::new();
    if !prefix.is_empty() {
        output.push(Part::literal(prefix));
    }
    for mut part in number::format(d, Mathematical::Finite(value))? {
        part.unit = Some(unit.to_owned());
        output.push(part);
    }
    if !suffix.is_empty() {
        output.push(Part::literal(suffix));
    }
    Ok(output)
}

pub(super) fn dispatch(
    vm: &mut Interpreter,
    m: &BytecodeGraph<'_>,
    id: u16,
    this: &Value,
    args: &[Value],
) -> Result<Value> {
    let d = brand(this, "RelativeTimeFormat")?;
    if id == INTL_RELATIVE_OPTIONS {
        return Ok(resolved(
            vm,
            &d,
            &["style", "numeric", "numberingSystem"],
            None,
        ));
    }
    let value = to_number(vm, m, arg(args, 0))?;
    let unit = string(vm, m, arg(args, 1))?;
    if !value.is_finite() {
        return Err(range_error("Relative time must be finite"));
    }
    Ok(number::finish(
        vm,
        parts(&d, value, &unit)?,
        id == INTL_RELATIVE_PARTS,
    ))
}
