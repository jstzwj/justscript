//! ECMA-402 NumberFormat and numeric toLocaleString entry points.
use super::*;
use fixed_decimal::{Decimal, Sign};
use js_runtime::object::PrimitiveBrand;

mod pattern;
pub(super) use pattern::{finish, format, Part};

pub(super) fn install(realm: &mut Realm, intl: &JsObject) {
    install_class(
        realm,
        intl,
        "NumberFormat",
        INTL_NUMBER_CTOR,
        0,
        &[
            ("resolvedOptions", INTL_NUMBER_OPTIONS, 0),
            ("formatToParts", INTL_NUMBER_PARTS, 1),
            ("formatRange", INTL_NUMBER_RANGE, 2),
            ("formatRangeToParts", INTL_NUMBER_RANGE_PARTS, 2),
        ],
        &[("format", INTL_NUMBER_FORMAT)],
    );
}

pub(super) fn numbering(
    vm: &mut Interpreter,
    m: &BytecodeGraph<'_>,
    opts: &Value,
    loc: &icu_locale::Locale,
) -> Result<String> {
    let ns = option(vm, m, opts, "numberingSystem", &[])?;
    if ns.as_deref().is_some_and(|v| !locale::valid_type(v)) {
        return Err(range_error("Invalid numbering system"));
    }
    let supported = |s: &String| data::lookup(&format!("numbers/{s}")).is_some();
    Ok(ns
        .filter(supported)
        .or_else(|| locale::keyword(loc, "nu").filter(supported))
        .unwrap_or_else(|| locale::numbers(loc).to_owned()))
}

pub(super) fn valid_currency(s: &str) -> bool {
    s.len() == 3 && s.bytes().all(|c| c.is_ascii_alphabetic())
}

fn valid_unit(s: &str) -> bool {
    if let Some((a, b)) = s.split_once("-per-") {
        return data::contains(data::UNITS, a) && data::contains(data::UNITS, b);
    }
    data::contains(data::UNITS, s)
}

fn grouping(
    vm: &mut Interpreter,
    m: &BytecodeGraph<'_>,
    opts: &Value,
    compact: bool,
) -> Result<String> {
    let v = get(vm, m, opts, "useGrouping")?;
    let default = if compact { "min2" } else { "auto" };
    if v.is_undefined() {
        return Ok(default.into());
    }
    if matches!(v.data(), ValueData::Boolean(true)) {
        return Ok("always".into());
    }
    if !v.to_boolean() {
        return Ok("false".into());
    }
    let raw = string(vm, m, v)?;
    match raw.as_str() {
        "true" | "false" => Ok(default.into()),
        "auto" | "min2" | "always" => Ok(raw),
        _ => Err(range_error("Invalid useGrouping option")),
    }
}

pub(super) fn settings(
    vm: &mut Interpreter,
    m: &BytecodeGraph<'_>,
    args: &[Value],
) -> Result<IntlData> {
    let (base, loc, opts) = locale::options(vm, m, args, true)?;
    let ns = numbering(vm, m, &opts, &loc)?;
    let locale = locale::with_extensions(base, &loc, &[("nu", &ns)]);
    let mut d = IntlData::new("NumberFormat", locale);
    d.options.push(("numberingSystem", ns));
    let style = option(
        vm,
        m,
        &opts,
        "style",
        &["decimal", "percent", "unit", "currency"],
    )?
    .unwrap_or_else(|| "decimal".into());
    let currency = option(vm, m, &opts, "currency", &[])?;
    if style == "currency" && currency.is_none() {
        return Err(type_error("Currency style requires a currency"));
    }
    if currency.as_deref().is_some_and(|s| !valid_currency(s)) {
        return Err(range_error("Invalid currency code"));
    }
    let currency_display = option(
        vm,
        m,
        &opts,
        "currencyDisplay",
        &["code", "symbol", "narrowSymbol", "name"],
    )?
    .unwrap_or_else(|| "symbol".into());
    let currency_sign = option(vm, m, &opts, "currencySign", &["standard", "accounting"])?
        .unwrap_or_else(|| "standard".into());
    let unit = option(vm, m, &opts, "unit", &[])?;
    if style == "unit" && unit.is_none() {
        return Err(type_error("Unit style requires a unit"));
    }
    if unit.as_deref().is_some_and(|s| !valid_unit(s)) {
        return Err(range_error("Invalid unit identifier"));
    }
    let unit_display = option(vm, m, &opts, "unitDisplay", &["short", "narrow", "long"])?
        .unwrap_or_else(|| "short".into());
    let notation = digits::notation(vm, m, &opts)?;
    let compact = notation == "compact";
    let mut defaults = (0, 3);
    if style == "currency" {
        let currency = currency.unwrap().to_ascii_uppercase();
        if notation == "standard" {
            let n = data::lookup(&format!("digits/{currency}"))
                .and_then(|s| s.parse().ok())
                .unwrap_or(2);
            defaults = (n, n);
        }
        d.options.extend([
            ("currency", currency),
            ("currencyDisplay", currency_display),
            ("currencySign", currency_sign),
        ]);
    } else if style == "unit" {
        d.options
            .extend([("unit", unit.unwrap()), ("unitDisplay", unit_display)]);
    } else if style == "percent" {
        defaults = (0, 0);
    }
    d.options.extend([("style", style), ("notation", notation)]);
    digits::set(vm, m, &opts, &mut d, defaults, compact)?;
    let display = option(vm, m, &opts, "compactDisplay", &["short", "long"])?
        .unwrap_or_else(|| "short".into());
    let group = grouping(vm, m, &opts, compact)?;
    let sign = option(
        vm,
        m,
        &opts,
        "signDisplay",
        &["auto", "always", "never", "exceptZero", "negative"],
    )?
    .unwrap_or_else(|| "auto".into());
    if compact {
        d.options.push(("compactDisplay", display));
    }
    d.options
        .extend([("useGrouping", group), ("signDisplay", sign)]);
    Ok(d)
}

pub(super) fn construct(
    vm: &mut Interpreter,
    m: &BytecodeGraph<'_>,
    args: &[Value],
) -> Result<Value> {
    let data = settings(vm, m, args)?;
    Ok(instance(vm, data))
}

#[derive(Clone, Debug)]
pub(super) enum Mathematical {
    Finite(Decimal),
    Infinity(bool),
    Nan,
}
impl Mathematical {
    pub(super) fn from_number(n: f64) -> Result<Self> {
        Ok(if n.is_nan() {
            Self::Nan
        } else if n.is_infinite() {
            Self::Infinity(n.is_sign_negative())
        } else {
            Self::Finite(digits::from_float(n)?)
        })
    }
}

fn mathematical(vm: &mut Interpreter, m: &BytecodeGraph<'_>, value: Value) -> Result<Mathematical> {
    let p = vm.to_primitive(m, value, crate::interp::ToPrimitiveHint::Number)?;
    if let ValueData::BigInt(big) = p.data() {
        let text = &js_runtime::value::bigint_ref(big).0;
        return Decimal::try_from_str(text)
            .map(Mathematical::Finite)
            .map_err(|_| range_error("Integer exceeds decimal capacity"));
    }
    let n = crate::interp::num_f64(&crate::interp::to_number_of_primitive(&p)?);
    // ToIntlMathematicalValue preserves exact StringNumericLiteral digits.
    // Number conversion still determines invalid syntax and overflow.
    if let ValueData::String(s) = p.data() {
        let text = s
            .as_str()
            .trim_matches(js_runtime::value::is_str_white_space);
        if n.is_finite() && n != 0.0 {
            if let Ok(mut decimal) = Decimal::try_from_str(text) {
                if decimal.sign() == Sign::Positive {
                    decimal.set_sign(Sign::None);
                }
                return Ok(Mathematical::Finite(decimal));
            }
            if text.starts_with('0')
                && text
                    .as_bytes()
                    .get(1)
                    .is_some_and(|c| matches!(c, b'x' | b'X' | b'o' | b'O' | b'b' | b'B'))
            {
                if let Some(big) = js_runtime::value::JsBigInt::parse(text) {
                    if let Ok(value) = Decimal::try_from_str(&big.0) {
                        return Ok(Mathematical::Finite(value));
                    }
                }
            }
        }
    }
    Mathematical::from_number(n)
}

pub(super) fn dispatch(
    vm: &mut Interpreter,
    m: &BytecodeGraph<'_>,
    id: u16,
    this: &Value,
    args: &[Value],
) -> Result<Value> {
    if matches!(id, INTL_NUMBER_LOCAL_NUMBER | INTL_NUMBER_LOCAL_BIGINT) {
        let brand = if id == INTL_NUMBER_LOCAL_NUMBER {
            PrimitiveBrand::Number
        } else {
            PrimitiveBrand::BigInt
        };
        let value = this_wrapper_value(this, brand)?;
        let data = settings(vm, m, args)?;
        let n = mathematical(vm, m, value)?;
        return Ok(finish(vm, format(&data, n)?, false));
    }
    let receiver = if matches!(id, INTL_NUMBER_OPTIONS | INTL_NUMBER_FORMAT) {
        unwrap_receiver(vm, m, this, "NumberFormat")?
    } else {
        this.clone()
    };
    let d = brand(&receiver, "NumberFormat")?;
    match id {
        INTL_NUMBER_OPTIONS => Ok(resolved(
            vm,
            &d,
            &[
                "numberingSystem",
                "style",
                "currency",
                "currencyDisplay",
                "currencySign",
                "unit",
                "unitDisplay",
                "minimumIntegerDigits",
                "minimumFractionDigits",
                "maximumFractionDigits",
                "minimumSignificantDigits",
                "maximumSignificantDigits",
                "useGrouping",
                "notation",
                "compactDisplay",
                "signDisplay",
                "roundingIncrement",
                "roundingMode",
                "roundingPriority",
                "trailingZeroDisplay",
            ],
            None,
        )),
        INTL_NUMBER_FORMAT => bound(vm, &receiver, INTL_NUMBER_BOUND, 1),
        INTL_NUMBER_BOUND | INTL_NUMBER_PARTS => {
            let n = mathematical(vm, m, arg(args, 0))?;
            Ok(finish(vm, format(&d, n)?, id == INTL_NUMBER_PARTS))
        }
        INTL_NUMBER_RANGE | INTL_NUMBER_RANGE_PARTS => {
            let start = arg(args, 0);
            let end = arg(args, 1);
            if start.is_undefined() || end.is_undefined() {
                return Err(type_error("Missing range endpoint"));
            }
            let a = mathematical(vm, m, start)?;
            let b = mathematical(vm, m, end)?;
            if matches!(a, Mathematical::Nan) || matches!(b, Mathematical::Nan) {
                return Err(range_error("NaN is not a valid range endpoint"));
            }
            let result = pattern::range(&d, format(&d, a)?, format(&d, b)?);
            Ok(finish(vm, result, id == INTL_NUMBER_RANGE_PARTS))
        }
        _ => unreachable!(),
    }
}
