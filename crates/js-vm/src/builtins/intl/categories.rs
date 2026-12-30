//! CLDR plural conditions. Only the generated CLDR rule data, never
//! JavaScript input, supplies formulas. Decimal operands retain trailing
//! zeroes and modulo information even for values too large for an f64.
use super::data;
use fixed_decimal::Decimal;

pub(super) fn rules(locale: &str, kind: &str) -> &'static str {
    let base = locale.split("-u-").next().unwrap_or(locale);
    data::lookup(&format!("{kind}/{base}"))
        .or_else(|| data::lookup(&format!("{kind}/{}", base.split('-').next()?)))
        .unwrap_or_default()
}

pub(super) fn categories(rules: &'static str) -> impl Iterator<Item = &'static str> {
    ["zero", "one", "two", "few", "many", "other"]
        .into_iter()
        .filter(move |&cat| {
            cat == "other"
                || rules
                    .split('|')
                    .any(|part| part.split_once(':').is_some_and(|(k, _)| k == cat))
        })
}

pub(super) fn range(locale: &str, left: &str, right: &'static str) -> &'static str {
    let language = locale.split('-').next().unwrap_or(locale);
    data::lookup(&format!("range/{language}/{left}/{right}")).unwrap_or(right)
}

struct Operands {
    integer: u64,
    fraction: u64,
    trimmed: u64,
    digits: u64,
    exponent: i16,
}

impl Operands {
    fn from_decimal(value: &Decimal, exponent: i16) -> Self {
        // Every modulus in the CLDR rules divides 10^9. Preserve the low
        // nine digits and an overflow digit to distinguish large numbers.
        let append = |n: u64, d: u8| {
            let n = n * 10 + u64::from(d);
            if n >= 1_000_000_000 {
                1_000_000_000 + n % 1_000_000_000
            } else {
                n
            }
        };
        let mut integer = 0;
        let mut fraction = 0;
        let mut trimmed = 0;
        let start = value.nonzero_magnitude_start().max(-exponent);
        let end = *value.magnitude_range().start();
        for p in (-exponent..=start).rev() {
            integer = append(integer, value.digit_at(p));
        }
        for p in (end..-exponent).rev() {
            let digit = value.digit_at(p);
            fraction = append(fraction, digit);
            if digit != 0 {
                trimmed = fraction;
            }
        }
        Self {
            integer,
            fraction,
            trimmed,
            digits: (-i32::from(end) - i32::from(exponent)).max(0) as u64,
            exponent,
        }
    }

    fn matches(&self, term: &str) -> bool {
        let (target, values, negated) = if let Some((key, v)) = term.split_once(" != ") {
            (key, v, true)
        } else {
            let (key, v) = term.split_once(" = ").expect("CLDR relation");
            (key, v, false)
        };
        let (operand, modulus) = target
            .split_once(" % ")
            .map_or((target, None), |(key, m)| (key, m.parse::<u64>().ok()));
        let mut value = match operand {
            "n" if self.fraction != 0 => return negated,
            "n" | "i" => self.integer,
            "v" => self.digits,
            "f" => self.fraction,
            "t" => self.trimmed,
            "e" => self.exponent as u64,
            _ => unreachable!("unsupported CLDR operand"),
        };
        if let Some(m) = modulus {
            value %= m;
        }
        negated
            != values.split(',').any(|part| {
                let (a, b) = part.split_once("..").unwrap_or((part, part));
                (a.parse::<u64>().unwrap()..=b.parse::<u64>().unwrap()).contains(&value)
            })
    }
}

pub(super) fn select(rules: &'static str, value: &Decimal, exponent: i16) -> &'static str {
    if rules.is_empty() {
        return "other";
    }
    let operands = Operands::from_decimal(value, exponent);
    for rule in rules.split('|') {
        let (name, expr) = rule.split_once(':').unwrap();
        if expr
            .split(" or ")
            .any(|clause| clause.split(" and ").all(|term| operands.matches(term)))
        {
            return name;
        }
    }
    "other"
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cldr_conditions_preserve_fraction_digits_and_large_integers() {
        for (lang, x, expected) in [
            ("en", "1", "one"),
            ("en", "1.00", "other"),
            ("gv", "1.5", "many"),
            ("gv", "20", "few"),
            ("ru", "100000000000000000000000000000000001", "one"),
        ] {
            assert_eq!(
                select(rules(lang, "cardinal"), &x.parse().unwrap(), 0),
                expected
            );
        }
    }
}
