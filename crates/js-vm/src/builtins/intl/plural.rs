//! ECMA-402 PluralRules.
use super::*;
use fixed_decimal::Decimal;

pub(super) fn install(realm: &mut Realm, intl: &JsObject) {
    install_class(
        realm,
        intl,
        "PluralRules",
        INTL_PLURAL_CTOR,
        0,
        &[
            ("resolvedOptions", INTL_PLURAL_OPTIONS, 0),
            ("select", INTL_PLURAL_SELECT, 1),
            ("selectRange", INTL_PLURAL_RANGE, 2),
        ],
        &[],
    );
}

pub(super) fn construct(
    vm: &mut Interpreter,
    m: &BytecodeGraph<'_>,
    args: &[Value],
) -> Result<Value> {
    let (base, _, opts) = locale::options(vm, m, args, true)?;
    let category = option(vm, m, &opts, "type", &["cardinal", "ordinal"])?
        .unwrap_or_else(|| "cardinal".into());
    let notation = digits::notation(vm, m, &opts)?;
    let compact = notation == "compact";
    let display = option(vm, m, &opts, "compactDisplay", &["short", "long"])?
        .unwrap_or_else(|| "short".into());
    let mut d = IntlData::new("PluralRules", base);
    d.options
        .extend([("type", category), ("notation", notation)]);
    if compact {
        d.options.push(("compactDisplay", display));
    }
    digits::set(vm, m, &opts, &mut d, (0, 3), compact)?;
    Ok(instance(vm, d))
}

fn plural_number(d: &IntlData, x: f64) -> Result<(Decimal, i16)> {
    let mut value = digits::from_float(x)?;
    let mag = value.nonzero_magnitude_start();
    let exponent = match d.get("notation") {
        "compact" => mag.clamp(0, 12) / 3 * 3,
        "scientific" => mag,
        "engineering" => mag.div_euclid(3) * 3,
        _ => 0,
    };
    value.multiply_pow10(-exponent);
    digits::round(d, &mut value);
    Ok((value, exponent))
}

pub(super) fn dispatch(
    vm: &mut Interpreter,
    m: &BytecodeGraph<'_>,
    id: u16,
    this: &Value,
    args: &[Value],
) -> Result<Value> {
    let d = brand(this, "PluralRules")?;
    let rules = categories::rules(&d.locale, d.get("type"));
    if id == INTL_PLURAL_OPTIONS {
        let categories = strings(vm, categories::categories(rules));
        return Ok(resolved(
            vm,
            &d,
            &[
                "type",
                "notation",
                "compactDisplay",
                "minimumIntegerDigits",
                "minimumFractionDigits",
                "maximumFractionDigits",
                "minimumSignificantDigits",
                "maximumSignificantDigits",
                "pluralCategories",
                "roundingIncrement",
                "roundingMode",
                "roundingPriority",
                "trailingZeroDisplay",
            ],
            Some(("pluralCategories", categories)),
        ));
    }
    let left = arg(args, 0);
    let right = arg(args, 1);
    let range = id == INTL_PLURAL_RANGE;
    if range && (left.is_undefined() || right.is_undefined()) {
        return Err(type_error("Both range endpoints are required"));
    }
    let x = to_number(vm, m, left)?;
    let y = if range { to_number(vm, m, right)? } else { x };
    if range && (x.is_nan() || y.is_nan()) {
        return Err(range_error("NaN is not a range endpoint"));
    }
    let category = |n: f64| -> Result<_> {
        if !n.is_finite() {
            return Ok(("other", None));
        }
        let (v, exponent) = plural_number(&d, n)?;
        Ok((categories::select(rules, &v, exponent), Some((v, exponent))))
    };
    let (a, value) = category(x)?;
    let selected = if range {
        let (b, other) = category(y)?;
        if value == other {
            a
        } else {
            categories::range(&d.locale, a, b)
        }
    } else {
        a
    };
    Ok(Value::string(selected))
}
