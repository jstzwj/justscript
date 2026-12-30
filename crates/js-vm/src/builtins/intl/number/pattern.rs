//! Decimal patterns are expanded to typed parts first. The string, range
//! and formatToParts entry points consume the same sequence.
use super::*;
use data::Table;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::builtins::intl) struct Part {
    pub kind: &'static str,
    pub value: String,
    pub source: Option<&'static str>,
    pub unit: Option<String>,
}

impl Part {
    pub fn new(kind: &'static str, value: impl Into<String>) -> Self {
        Self {
            kind,
            value: value.into(),
            source: None,
            unit: None,
        }
    }

    pub fn literal(value: impl Into<String>) -> Self {
        Self::new("literal", value)
    }
    pub fn source(mut self, source: &'static str) -> Self {
        self.source = Some(source);
        self
    }
}

pub(in crate::builtins::intl) fn finish(
    vm: &Interpreter,
    parts: Vec<Part>,
    to_parts: bool,
) -> Value {
    if !to_parts {
        return Value::string(parts.into_iter().map(|p| p.value).collect::<String>());
    }
    make_array(
        parts
            .into_iter()
            .map(|p| {
                let mut fields = vec![
                    ("type", Value::string(p.kind)),
                    ("value", Value::string(p.value)),
                ];
                if let Some(s) = p.source {
                    fields.push(("source", Value::string(s)));
                }
                if let Some(u) = p.unit {
                    fields.push(("unit", Value::string(u)));
                }
                object(vm, &fields)
            })
            .collect(),
        vm.array_prototype(),
    )
}

struct Pattern<'a> {
    table: &'a Table,
    d: &'a IntlData,
    ns: &'a str,
    digits: [char; 10],
}

impl<'a> Pattern<'a> {
    fn new(table: &'a Table, d: &'a IntlData) -> Self {
        let ns = d.get("numberingSystem");
        let mut digits = ['0', '1', '2', '3', '4', '5', '6', '7', '8', '9'];
        if let Some(s) = data::lookup(&format!("numbers/{ns}")) {
            for (digit, c) in digits.iter_mut().zip(s.chars()) {
                *digit = c;
            }
        }
        Self {
            table,
            d,
            ns,
            digits,
        }
    }

    fn lookup(&self, key: &str) -> Option<&'a str> {
        self.table
            .find(&format!("{}/{key}", self.ns))
            .or_else(|| self.table.find(&format!("latn/{key}")))
    }

    fn symbol(&self, key: &str, default: &'static str) -> &'a str {
        if let Some(s) = self.table.find(&format!("{}/{key}", self.ns)) {
            return s;
        }
        match (self.ns, key) {
            ("arab" | "arabext", "decimal") => "٫",
            ("arab" | "arabext", "group") => "٬",
            ("arab", "percentSign") => "٪؜",
            ("arab", "minusSign") => "؜-",
            ("arab", "plusSign") => "؜+",
            _ => self.lookup(key).unwrap_or(default),
        }
    }

    fn mantissa(&self, value: &Decimal, compact: bool) -> Vec<Part> {
        let mut parts = Vec::new();
        let pattern = self.lookup("decimal/standard").unwrap_or("#,##0.###");
        let mut groups = pattern.split('.').next().unwrap().rsplit(',');
        let primary = groups.next().unwrap_or("###").len() as i16;
        let secondary = groups
            .next()
            .filter(|_| groups.next().is_some())
            .map(|s| s.len() as i16)
            .unwrap_or(primary);
        let min = match self.d.get("useGrouping") {
            "false" => i32::MAX,
            "min2" => 2,
            "always" => 1,
            _ if compact => 2,
            _ => self.table.get("minGrouping").parse().unwrap_or(1),
        };
        let range = value.magnitude_range();
        let start = *range.end();
        let end = *range.start();
        let group = start as i32 - primary as i32 + 1 >= min && primary > 0 && secondary > 0;
        let mut integer = String::new();
        for p in (0..=start.max(0)).rev() {
            integer.push(self.digits[value.digit_at(p) as usize]);
            if group && p >= primary && (p - primary) % secondary == 0 {
                parts.push(Part::new("integer", std::mem::take(&mut integer)));
                parts.push(Part::new("group", self.symbol("group", ",")));
            }
        }
        parts.push(Part::new("integer", integer));
        if end < 0 {
            parts.push(Part::new("decimal", self.symbol("decimal", ".")));
            let fraction = (end..0)
                .rev()
                .map(|p| self.digits[value.digit_at(p) as usize])
                .collect::<String>();
            parts.push(Part::new("fraction", fraction));
        }
        parts
    }

    fn compact_pattern(&self, mag: i16, cat: &str) -> Option<&'a str> {
        let display = self.d.get("compactDisplay");
        let key = format!("decimal/{display}/{}", mag.min(14));
        self.lookup(&format!("{key}/{cat}"))
            .or_else(|| self.lookup(&format!("{key}/other")))
    }

    fn exponent(&self, mag: i16) -> i16 {
        match self.d.get("notation") {
            "scientific" => mag,
            "engineering" => mag.div_euclid(3) * 3,
            "compact" if mag >= 3 => {
                let Some(pattern) = self.compact_pattern(mag, "other") else {
                    return 0;
                };
                if pattern == "0" {
                    return 0;
                }
                let zeros = pattern.bytes().filter(|&c| c == b'0').count().max(1) as i16;
                (mag.min(14) + 1 - zeros).max(0)
            }
            _ => 0,
        }
    }

    fn decimal_parts(&self, mut original: Decimal) -> (Vec<Part>, bool, bool, &'static str) {
        if self.d.get("style") == "percent" {
            original.multiply_pow10(2);
        }
        let mag = original.nonzero_magnitude_start();
        let mut exponent = self.exponent(mag);
        let scaled = |exp| {
            let mut v = original.clone();
            v.multiply_pow10(-exp);
            digits::round(self.d, &mut v);
            v
        };
        let mut value = scaled(exponent);
        let mut rounded_mag = value.nonzero_magnitude_start().saturating_add(exponent);
        if rounded_mag > mag && !value.is_zero() {
            exponent = self.exponent(rounded_mag);
            value = scaled(exponent);
            rounded_mag = value.nonzero_magnitude_start().saturating_add(exponent);
        }
        let compact = self.d.get("notation") == "compact";
        let category = categories::select(
            categories::rules(&self.d.locale, "cardinal"),
            &value,
            exponent,
        );
        let mut parts = self.mantissa(&value, compact);
        if matches!(self.d.get("notation"), "engineering" | "scientific") {
            parts.push(Part::new(
                "exponentSeparator",
                self.symbol("exponential", "E"),
            ));
            if exponent < 0 {
                parts.push(Part::new(
                    "exponentMinusSign",
                    self.symbol("minusSign", "-"),
                ));
            }
            let digits = exponent
                .unsigned_abs()
                .to_string()
                .bytes()
                .map(|b| self.digits[(b - b'0') as usize])
                .collect::<String>();
            parts.push(Part::new("exponentInteger", digits));
        } else if compact && exponent > 0 {
            if let Some(pattern) = self.compact_pattern(rounded_mag, category) {
                let text = pattern.replace('\'', "");
                let first = text.find('0').unwrap_or(text.len());
                let last = text.rfind('0').map_or(text.len(), |i| i + 1);
                parts = surround("compact", &text[..first], parts, &text[last..]);
            }
        }
        (
            parts,
            value.sign() == Sign::Negative,
            value.is_zero(),
            category,
        )
    }

    fn unit_pattern(&self, unit: &str, width: &str, category: &str) -> String {
        let base = format!("u/{width}/{unit}");
        if let Some(pattern) = self
            .table
            .find(&format!("{base}/{category}"))
            .or_else(|| self.table.find(&format!("{base}/other")))
        {
            return pattern.into();
        }
        if let Some((a, b)) = unit.split_once("-per-") {
            let top = self.unit_pattern(a, width, category);
            let bottom = format!("u/{width}/{b}");
            if let Some(per) = self.table.find(&format!("{bottom}/perUnitPattern")) {
                return per.replace("{0}", &top);
            }
            let name = self.unit_pattern(b, width, "one").replace("{0}", "");
            let per = self
                .table
                .find(&format!("u/{width}/per"))
                .unwrap_or("{0}/{1}");
            return per.replace("{0}", &top).replace("{1}", name.trim());
        }
        format!("{{0}} {unit}")
    }

    fn currency(&self, category: &str) -> &'a str {
        let code = self.d.get("currency");
        let lookup = |key: &str| self.table.find(&format!("c/{code}/{key}"));
        match self.d.get("currencyDisplay") {
            "name" => lookup(category)
                .or_else(|| lookup("other"))
                .or_else(|| lookup("displayName")),
            "code" => None,
            "narrowSymbol" => lookup("symbol-alt-narrow").or_else(|| lookup("symbol")),
            _ => lookup("symbol"),
        }
        .unwrap_or(code)
    }

    fn affixes(
        &self,
        pattern: &str,
        mut parts: Vec<Part>,
        currency: &str,
        sign: Option<bool>,
    ) -> Vec<Part> {
        let (positive, negative) = pattern
            .split_once(';')
            .map_or((pattern, None), |(a, b)| (a, Some(b)));
        let skeleton = if sign == Some(true) {
            negative.unwrap_or(positive)
        } else {
            positive
        };
        let mut output = Vec::new();
        if let Some(minus) = sign {
            if !minus || negative.is_none() {
                output.push(self.sign(minus));
            }
        }
        for ch in skeleton.chars() {
            match ch {
                '#' | '0' | '.' | ',' => output.append(&mut parts),
                '¤' => output.push(Part::new("currency", currency)),
                '%' => output.push(Part::new("percentSign", self.symbol("percentSign", "%"))),
                '-' => output.push(self.sign(true)),
                '\'' => {}
                _ => append_literal(&mut output, &ch.to_string()),
            }
        }
        output
    }

    fn sign(&self, minus: bool) -> Part {
        if minus {
            Part::new("minusSign", self.symbol("minusSign", "-"))
        } else {
            Part::new("plusSign", self.symbol("plusSign", "+"))
        }
    }
}

fn append_literal(out: &mut Vec<Part>, s: &str) {
    if s.is_empty() {
        return;
    }
    if let Some(last) = out.last_mut().filter(|p| p.kind == "literal") {
        last.value.push_str(s);
    } else {
        out.push(Part::literal(s));
    }
}

fn surround(kind: &'static str, before: &str, parts: Vec<Part>, after: &str) -> Vec<Part> {
    let mut result = Vec::new();
    let side = |out: &mut Vec<Part>, s: &str| {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            append_literal(out, s);
            return;
        }
        append_literal(out, &s[..s.len() - s.trim_start().len()]);
        out.push(Part::new(kind, trimmed));
        append_literal(out, &s[s.trim_end().len()..]);
    };
    side(&mut result, before);
    if !parts.is_empty() {
        result.extend(parts);
    }
    side(&mut result, after);
    result
}

pub(in crate::builtins::intl) fn format(d: &IntlData, n: Mathematical) -> Result<Vec<Part>> {
    let table = data::numbers(&d.locale);
    let fmt = Pattern::new(&table, d);
    let nan = matches!(n, Mathematical::Nan);
    let (parts, negative, zero, category) = match n {
        Mathematical::Finite(value) => fmt.decimal_parts(value),
        Mathematical::Infinity(negative) => (
            vec![Part::new("infinity", fmt.symbol("infinity", "∞"))],
            negative,
            false,
            "other",
        ),
        Mathematical::Nan => (
            vec![Part::new("nan", fmt.symbol("nan", "NaN"))],
            false,
            false,
            "other",
        ),
    };
    let sign = match d.get("signDisplay") {
        "never" => None,
        "always" => Some(negative),
        "exceptZero" => (!zero && !nan).then_some(negative),
        "negative" => (!zero && negative).then_some(true),
        _ => negative.then_some(true),
    };
    let plain = || fmt.lookup("decimal/standard").unwrap_or("#,##0.###");
    Ok(match d.get("style") {
        "percent" => fmt.affixes(
            fmt.lookup("percent/standard").unwrap_or("#,##0%"),
            parts,
            "",
            sign,
        ),
        "currency" => {
            let currency = fmt.currency(category);
            if d.get("currencyDisplay") == "name" {
                let pattern = fmt
                    .lookup(&format!("currency/unitPattern-count-{category}"))
                    .or_else(|| fmt.lookup("currency/unitPattern-count-other"))
                    .unwrap_or("{0} {1}");
                let pattern = pattern.replace("{1}", currency);
                let (left, right) = pattern.split_once("{0}").unwrap_or(("", currency));
                surround(
                    "currency",
                    left,
                    fmt.affixes(plain(), parts, "", sign),
                    right,
                )
            } else {
                let style = if d.get("currencySign") == "accounting" {
                    "accounting"
                } else {
                    "standard"
                };
                let mut pattern = fmt
                    .lookup(&format!("currency/{style}"))
                    .unwrap_or("¤#,##0.00");
                if currency.chars().last().is_some_and(char::is_alphabetic) {
                    pattern = fmt
                        .lookup(&format!("currency/{style}-alphaNextToNumber"))
                        .unwrap_or(pattern);
                }
                fmt.affixes(pattern, parts, currency, sign)
            }
        }
        "unit" => {
            let pattern = fmt.unit_pattern(d.get("unit"), d.get("unitDisplay"), category);
            if let Some((left, right)) = pattern.split_once("{0}") {
                surround("unit", left, fmt.affixes(plain(), parts, "", sign), right)
            } else {
                vec![Part::new("unit", pattern)]
            }
        }
        _ => fmt.affixes(plain(), parts, "", sign),
    })
}

pub(super) fn range(d: &IntlData, mut left: Vec<Part>, mut right: Vec<Part>) -> Vec<Part> {
    let table = data::numbers(&d.locale);
    let fmt = Pattern::new(&table, d);
    if left == right {
        let approx = fmt.symbol("approximatelySign", "~");
        let sign = Part::new("approximatelySign", approx);
        let i = if fmt
            .lookup("approximately")
            .is_some_and(|p| p.starts_with("{0}"))
        {
            left.len()
        } else {
            0
        };
        left.insert(i, sign);
        return left.into_iter().map(|p| p.source("shared")).collect();
    }
    // Collapse equal affixes but never collapse numerical fields.
    let mut prefix = 0;
    let mut suffix = 0;
    let affix = |s: &Part| {
        matches!(
            s.kind,
            "currency" | "plusSign" | "minusSign" | "literal" | "unit" | "percentSign"
        )
    };
    for (a, b) in left.iter().zip(&right) {
        if a != b || !affix(a) {
            break;
        }
        prefix += 1;
    }
    for (a, b) in left.iter().rev().zip(right.iter().rev()) {
        if a != b || !affix(a) || prefix + suffix >= left.len().min(right.len()) {
            break;
        }
        suffix += 1;
    }
    if prefix == 1 && left[0].kind == "currency" {
        prefix = 0;
    }
    let mut out = Vec::new();
    let common_tail = left.split_off(left.len() - suffix);
    right.truncate(right.len() - suffix);
    out.extend(left.drain(..prefix).map(|p| p.source("shared")));
    right.drain(..prefix);
    let separator = fmt
        .lookup("range")
        .unwrap_or("{0}–{1}")
        .replace("{0}", "")
        .replace("{1}", "");
    let extra = left.first().is_some_and(affix) || right.first().is_some_and(affix);
    let separator = if extra && !separator.contains(char::is_whitespace) {
        format!(" {separator} ")
    } else {
        separator
    };
    out.extend(left.into_iter().map(|p| p.source("startRange")));
    out.push(Part::literal(separator).source("shared"));
    out.extend(right.into_iter().map(|p| p.source("endRange")));
    out.extend(common_tail.into_iter().map(|p| p.source("shared")));
    out
}
