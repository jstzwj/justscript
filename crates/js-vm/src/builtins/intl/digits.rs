//! Shared SetNumberFormatDigitOptions and decimal rounding for the Intl
//! formatters. Keep observable reads and numeric conversions in spec order.
use super::*;
use fixed_decimal::{
    Decimal, FloatPrecision, RoundingIncrement, SignedRoundingMode as Mode,
    UnsignedRoundingMode as Unsigned,
};

pub(super) fn notation(
    vm: &mut Interpreter,
    m: &BytecodeGraph<'_>,
    opts: &Value,
) -> Result<String> {
    Ok(option(
        vm,
        m,
        opts,
        "notation",
        &["standard", "scientific", "engineering", "compact"],
    )?
    .unwrap_or_else(|| "standard".into()))
}

pub(super) fn set(
    vm: &mut Interpreter,
    m: &BytecodeGraph<'_>,
    opts: &Value,
    data: &mut IntlData,
    defaults: (i32, i32),
    compact: bool,
) -> Result<()> {
    let min_int = get(vm, m, opts, "minimumIntegerDigits")?;
    let min_int = integer_option(vm, m, min_int, 1, 21)?.unwrap_or(1);
    let min_fd = get(vm, m, opts, "minimumFractionDigits")?;
    let max_fd = get(vm, m, opts, "maximumFractionDigits")?;
    let min_sd = get(vm, m, opts, "minimumSignificantDigits")?;
    let max_sd = get(vm, m, opts, "maximumSignificantDigits")?;
    let increment = get(vm, m, opts, "roundingIncrement")?;
    let inc = integer_option(vm, m, increment, 1, 5000)?.unwrap_or(1);
    if !matches!(
        inc,
        1 | 2 | 5 | 10 | 20 | 25 | 50 | 100 | 200 | 250 | 500 | 1000 | 2000 | 2500 | 5000
    ) {
        return Err(range_error("Invalid Intl rounding increment"));
    }
    let mode = option(
        vm,
        m,
        opts,
        "roundingMode",
        &[
            "ceil",
            "floor",
            "expand",
            "trunc",
            "halfCeil",
            "halfFloor",
            "halfExpand",
            "halfTrunc",
            "halfEven",
        ],
    )?
    .unwrap_or_else(|| "halfExpand".into());
    let mut priority = option(
        vm,
        m,
        opts,
        "roundingPriority",
        &["auto", "morePrecision", "lessPrecision"],
    )?
    .unwrap_or_else(|| "auto".into());
    let trailing = option(
        vm,
        m,
        opts,
        "trailingZeroDisplay",
        &["auto", "stripIfInteger"],
    )?
    .unwrap_or_else(|| "auto".into());
    let has_sd = !min_sd.is_undefined() || !max_sd.is_undefined();
    let has_fd = !min_fd.is_undefined() || !max_fd.is_undefined();
    let need_sd = priority != "auto" || has_sd;
    let need_fd = priority != "auto" || (!has_sd && (!compact || has_fd));
    let mut significant = None;
    let mut fraction = None;
    if need_sd {
        let min = integer_option(vm, m, min_sd, 1, 21)?.unwrap_or(1);
        let max = integer_option(vm, m, max_sd, min, 21)?.unwrap_or(21);
        significant = Some((min, max));
    }
    if need_fd {
        let min = integer_option(vm, m, min_fd, 0, 100)?;
        let max = integer_option(vm, m, max_fd, 0, 100)?;
        let min = min.unwrap_or_else(|| defaults.0.min(max.unwrap_or(100)));
        let default_max = if inc != 1 { defaults.0 } else { defaults.1 };
        let max = max.unwrap_or_else(|| default_max.max(min));
        if min > max {
            return Err(range_error("Inconsistent fraction digit limits"));
        }
        fraction = Some((min, max));
    }
    if !need_sd && !need_fd {
        fraction = Some((0, 0));
        significant = Some((1, 2));
        priority = "morePrecision".into();
    }
    if inc != 1 {
        if significant.is_some() {
            return Err(type_error("Rounding increments require fraction digits"));
        }
        if fraction.is_some_and(|(min, max)| min != max) {
            return Err(range_error("Rounding increments require a fixed precision"));
        }
    }
    data.options
        .push(("minimumIntegerDigits", min_int.to_string()));
    if let Some((min, max)) = fraction {
        data.options.extend([
            ("minimumFractionDigits", min.to_string()),
            ("maximumFractionDigits", max.to_string()),
        ]);
    }
    if let Some((min, max)) = significant {
        data.options.extend([
            ("minimumSignificantDigits", min.to_string()),
            ("maximumSignificantDigits", max.to_string()),
        ]);
    }
    data.options.extend([
        ("roundingIncrement", inc.to_string()),
        ("roundingMode", mode),
        ("roundingPriority", priority),
        ("trailingZeroDisplay", trailing),
    ]);
    Ok(())
}

pub(super) fn from_float(x: f64) -> Result<Decimal> {
    Decimal::try_from_f64(x, FloatPrecision::RoundTrip)
        .map_err(|_| range_error("Invalid decimal value"))
}

fn rounding_mode(value: &str) -> Mode {
    match value {
        "ceil" => Mode::Ceil,
        "floor" => Mode::Floor,
        "halfCeil" => Mode::HalfCeil,
        "halfFloor" => Mode::HalfFloor,
        "expand" => Mode::Unsigned(Unsigned::Expand),
        "trunc" => Mode::Unsigned(Unsigned::Trunc),
        "halfTrunc" => Mode::Unsigned(Unsigned::HalfTrunc),
        "halfEven" => Mode::Unsigned(Unsigned::HalfEven),
        _ => Mode::Unsigned(Unsigned::HalfExpand),
    }
}

/// Round at a decimal magnitude, including increments such as 0.025.
/// Decompose the coefficient so the rounding operation stays exact.
pub(super) fn round(d: &IntlData, value: &mut Decimal) {
    let max_sig = d.get("maximumSignificantDigits").parse::<i16>().ok();
    let max_frac = d.get("maximumFractionDigits").parse::<i16>().ok();
    let significant = max_sig.map(|n| value.nonzero_magnitude_start() + 1 - n);
    let use_sig = match (significant, max_frac) {
        (Some(a), Some(b)) => {
            if d.get("roundingPriority") == "morePrecision" {
                a <= -b
            } else {
                a > -b
            }
        }
        (Some(_), None) => true,
        _ => false,
    };
    let mut magnitude = if use_sig {
        significant.unwrap()
    } else {
        -max_frac.unwrap_or(0)
    };
    let mut inc = d.get("roundingIncrement").parse::<u16>().unwrap_or(1);
    while inc >= 10 && inc % 10 == 0 {
        magnitude += 1;
        inc /= 10;
    }
    let increment = match inc {
        2 => RoundingIncrement::MultiplesOf2,
        5 => RoundingIncrement::MultiplesOf5,
        25 => RoundingIncrement::MultiplesOf25,
        _ => RoundingIncrement::MultiplesOf1,
    };
    value.round_with_mode_and_increment(magnitude, rounding_mode(d.get("roundingMode")), increment);
    value.trim_start();
    value.trim_end();
    let last = if use_sig {
        value.nonzero_magnitude_start() + 1
            - d.get("minimumSignificantDigits")
                .parse::<i16>()
                .unwrap_or(1)
    } else {
        -d.get("minimumFractionDigits").parse::<i16>().unwrap_or(0)
    };
    if last < 0 {
        value.pad_end(last);
    }
    if d.get("trailingZeroDisplay") == "stripIfInteger" {
        value.trim_end_if_integer();
    }
    value.pad_start(d.get("minimumIntegerDigits").parse().unwrap_or(1));
}
